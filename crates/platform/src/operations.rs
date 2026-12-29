//! A late callback or a stale Cancel button can only address its original job.
use crate::{download::Progress, identity::random_id, projects::valid_project};
use anyhow::{Result, ensure};
use serde::Serialize;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Debug, Serialize)]
pub struct Event {
    pub project_id: String,
    pub operation_id: String,
    pub sequence: u64,
    #[serde(flatten)]
    pub progress: Progress,
}

#[derive(Clone)]
pub struct Operation {
    id: String,
    project: String,
    token: CancellationToken,
    sequence: Arc<AtomicU64>,
}

impl Operation {
    pub fn new(project: &str) -> Result<Self> {
        ensure!(valid_project(project), "Неизвестный проект.");
        Ok(Self {
            id: random_id(),
            project: project.into(),
            token: CancellationToken::new(),
            sequence: Arc::default(),
        })
    }
    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn project(&self) -> &str {
        &self.project
    }
    pub fn token(&self) -> CancellationToken {
        self.token.clone()
    }
    pub fn owns(&self, project: &str, id: &str) -> bool {
        self.project == project && self.id == id
    }
    pub fn cancel(&self, project: &str, id: &str) -> bool {
        if !self.owns(project, id) {
            return false;
        }
        self.token.cancel();
        true
    }
    pub fn event(&self, progress: Progress) -> Event {
        Event {
            project_id: self.project.clone(),
            operation_id: self.id.clone(),
            sequence: self.sequence.fetch_add(1, Ordering::Relaxed) + 1,
            progress,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::download::progress;

    #[test]
    fn late_cancel_and_progress_cannot_change_another_job() -> Result<()> {
        let a = Operation::new("amber")?;
        let b = Operation::new("azure")?;
        let first = a.event(progress("verify", 0, 20));
        let last = a.event(progress("download", 20, 20));
        assert_eq!(last.sequence, first.sequence + 1);
        assert!(!b.owns(&last.project_id, &last.operation_id));
        assert!(!b.cancel("azure", &first.operation_id));
        assert!(!b.cancel("amber", b.id()));
        assert!(!b.token().is_cancelled());
        assert!(b.cancel("azure", b.id()));
        assert!(b.token().is_cancelled());
        assert!(!a.token().is_cancelled());
        assert!(Operation::new("..").is_err());
        Ok(())
    }
}
