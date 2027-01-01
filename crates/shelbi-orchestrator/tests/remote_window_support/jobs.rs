//! Commands on the fixture project. Not part of `mod.rs`, because each test
//! binary compiles that for itself and not all of them use this on Windows.

use crate::remote_window_support::PROJECT;

/// Two of the project's commands: `j1` runs (its terminal gone), `j2` failed.
pub fn jobs() {
    use shelbi_state::awareness::{
        job_output_path, record_finished_jobs, update_awareness, Job, JobKind, JobPlace, JobRecord, JobStatus,
    };
    let now = chrono::Utc::now();
    let job = |id: &str| {
        let log = job_output_path(PROJECT, id).unwrap();
        std::fs::create_dir_all(log.parent().unwrap()).unwrap();
        std::fs::write(&log, format!("{id} printed this\n")).unwrap();
        Job {
            id: id.into(),
            kind: JobKind::Command,
            target: "make".into(),
            label: Some("build".into()),
            started_at: now,
            runner_pid: None,
            estimate: Some(std::time::Duration::from_secs(60)),
            next_alert_at: None,
            started_by: None,
            started_in: Some(JobPlace::Orchestrator),
            remote: None,
        }
    };
    update_awareness(PROJECT, |s| {
        s.jobs = vec![job("j1")];
        Ok(())
    })
    .unwrap();
    record_finished_jobs(PROJECT, vec![JobRecord::finished(&job("j2"), JobStatus::Failed, now)], now).unwrap();
}
