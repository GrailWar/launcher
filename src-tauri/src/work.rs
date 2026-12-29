//! One mutating job at a time. Navigation can change independently of the
//! job; the WebView can only address the exact job represented by a button.
use crate::actions::Operation;
use anyhow::{Result, ensure};
use gw_platform::{
    download::Progress,
    operations::{Event, Operation as Handle},
};
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    Busy,
    Access,
    Selection,
    Network,
    Storage,
    Steam,
    Unsupported,
    Download,
    Recovery,
    Update,
    Session,
    Install,
    Cancelled,
}
impl std::fmt::Display for Reason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for Reason {}
impl Reason {
    pub fn classify(e: &anyhow::Error, op: Operation, phase: Option<&str>) -> Self {
        if e.is::<gw_platform::download::DiskFull>()
            || e.downcast_ref::<std::io::Error>()
                .is_some_and(|v| v.kind() == std::io::ErrorKind::StorageFull)
        {
            return Self::Storage;
        }
        match gw_platform::api::http_status(e) {
            Some(401 | 403) => return Self::Access,
            Some(404 | 409) => return Self::Selection,
            Some(426) => return Self::Update,
            _ => {}
        }
        if gw_platform::api::network_error(e) {
            return Self::Network;
        }
        if let Some(reason) = e.downcast_ref::<Reason>() {
            return *reason;
        }
        if phase == Some("download") {
            return Self::Download;
        }
        match op {
            Operation::Upgrade => Self::Update,
            Operation::Steam => Self::Steam,
            Operation::Restore => Self::Recovery,
            Operation::Play | Operation::LoadMap | Operation::Prelaunch
                if phase.is_none() || phase == Some("prelaunch") =>
            {
                Self::Session
            }
            _ => Self::Install,
        }
    }
}

#[derive(Clone, Serialize)]
pub struct Snapshot {
    pub project_id: String,
    pub operation_id: String,
    pub sequence: u64,
    pub kind: Operation,
    pub can_cancel: bool,
    pub progress: Option<Event>,
}

#[derive(Clone, Serialize)]
pub struct Failure {
    pub project_id: String,
    pub operation_id: String,
    pub code: Reason,
    pub progress: Option<Box<Event>>,
}

impl Failure {
    pub fn rejected(project: &str, code: Reason) -> Self {
        Self {
            project_id: project.into(),
            operation_id: String::new(),
            code,
            progress: None,
        }
    }
}

struct JobState {
    handle: Handle,
    snapshot: Snapshot,
}

#[derive(Default)]
pub struct Work {
    current: Option<JobState>,
    failures: BTreeMap<String, Failure>,
}

impl Work {
    pub fn can_cancel(&self) -> bool {
        self.current
            .as_ref()
            .is_some_and(|job| job.snapshot.can_cancel)
    }
    pub fn active(&self) -> bool {
        self.current.is_some()
    }
    pub fn owns(&self, project: &str, id: &str) -> bool {
        self.current
            .as_ref()
            .is_some_and(|job| job.handle.owns(project, id))
    }
    pub fn begin(&mut self, project: &str, kind: Operation) -> Result<Handle> {
        ensure!(self.current.is_none(), "Дождитесь окончания операции.");
        let handle = Handle::new(project)?;
        self.failures.remove(project);
        self.current = Some(JobState {
            snapshot: Snapshot {
                project_id: project.into(),
                operation_id: handle.id().into(),
                sequence: 0,
                kind,
                can_cancel: !matches!(
                    kind,
                    Operation::Clean | Operation::Restore | Operation::Steam | Operation::Remove
                ),
                progress: None,
            },
            handle: handle.clone(),
        });
        Ok(handle)
    }
    pub fn snapshot(&self) -> Option<Snapshot> {
        self.current.as_ref().map(|j| j.snapshot.clone())
    }
    pub fn previous(&self, id: &str) -> Option<Failure> {
        self.failures.get(id).cloned()
    }
    pub fn reset_history(&mut self) {
        self.failures.clear()
    }
    pub fn cancel(&mut self, project: &str, id: &str) -> bool {
        let Some(job) = self.current.as_mut() else {
            return false;
        };
        if !job.snapshot.can_cancel || !job.handle.cancel(project, id) {
            return false;
        }
        job.snapshot.can_cancel = false;
        true
    }
    pub fn report(&mut self, handle: &Handle, progress: Progress) -> Option<Event> {
        let job = self.current.as_mut()?;
        if !job.handle.owns(handle.project(), handle.id()) || job.handle.token().is_cancelled() {
            return None;
        }
        if matches!(
            job.snapshot.kind,
            Operation::Play
                | Operation::Prelaunch
                | Operation::LoadMap
                | Operation::Install
                | Operation::Auto
                | Operation::Upgrade
                | Operation::Repair
        ) {
            job.snapshot.can_cancel = !matches!(progress.phase.as_str(), "commit" | "ready");
        }
        let event = job.handle.event(progress);
        job.snapshot.sequence = event.sequence;
        job.snapshot.progress = Some(event.clone());
        Some(event)
    }
    pub fn connecting(&mut self, handle: &Handle) {
        if let Some(job) = self.current.as_mut()
            && job.handle.owns(handle.project(), handle.id())
        {
            job.snapshot.progress = None;
            job.snapshot.can_cancel = !handle.token().is_cancelled();
        }
    }
    pub fn failure(&mut self, op: &Handle, code: Reason) -> Failure {
        let mut failure = Failure {
            project_id: op.project().into(),
            operation_id: op.id().into(),
            code,
            progress: None,
        };
        if self.owns(op.project(), op.id()) {
            failure.progress = self
                .current
                .as_ref()
                .and_then(|job| job.snapshot.progress.clone())
                .map(Box::new);
            if op.token().is_cancelled() {
                failure.code = Reason::Cancelled;
            }
            self.failures
                .insert(op.project().to_owned(), failure.clone());
        }
        failure
    }
    pub fn finish(&mut self, op: &Handle) {
        if self.owns(op.project(), op.id()) {
            self.current = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gw_platform::download::progress;

    #[test]
    fn cancellation_and_progress_require_the_original_operation() -> Result<()> {
        let mut jobs = Work::default();
        let a = jobs.begin("amber", Operation::Install)?;
        assert!(jobs.begin("amber", Operation::Play).is_err());
        let p = jobs.report(&a, progress("download", 42, 100)).unwrap();
        assert_eq!(p.sequence, 1);
        assert!(!jobs.cancel("snow", a.id()));
        assert!(jobs.cancel("amber", a.id()));
        assert!(!jobs.cancel("amber", a.id()));
        assert!(jobs.report(&a, progress("download", 80, 100)).is_none());
        assert_eq!(jobs.failure(&a, Reason::Download).code, Reason::Cancelled);
        jobs.finish(&a);
        let b = jobs.begin("snow", Operation::Play)?;
        assert_eq!(
            jobs.previous("amber")
                .unwrap()
                .progress
                .unwrap()
                .progress
                .done,
            42
        );
        assert!(jobs.previous("snow").is_none());
        assert!(jobs.report(&a, progress("ready", 1, 1)).is_none());
        jobs.finish(&a);
        assert!(!jobs.cancel("snow", a.id()));
        assert!(!jobs.cancel("amber", b.id()));
        jobs.report(&b, progress("commit", 0, 0));
        assert!(!jobs.cancel("snow", b.id()));
        jobs.connecting(&b);
        assert!(jobs.cancel("snow", b.id()));
        jobs.finish(&b);
        assert!(!jobs.active());
        Ok(())
    }
}
