//! The render strip: a small panel in the corner of the workspace, there while an export or a
//! bounce runs in the background and until what it came to has been read. A running job has a
//! bar, what it is at, how long it has been at it and Cancel (`jobs.<id>.cancel`); one that has
//! ended says so, with its folder (`jobs.done.<id>.reveal` shows the file there) or why it failed,
//! until it is dismissed (`jobs.done.<id>.dismiss`). The jobs themselves are the session's
//! (`jobs` in `inspect`, `job.list`): this carries them on once a frame and lists them.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};

use craft::timeline::ui::{RenderItemId, RenderQueueEvent, RenderQueueItem, RenderQueueList, RenderQueueStyle, RenderStatus};
use craft::ui::contract::Bind;
use loopcraft_engine::jobs::Finished;
use serde_json::Value;

use crate::LoopcraftApp;

/// Seconds a job that ended well stays up by itself; one that failed stays until dismissed.
const SHOWN_SECS: f64 = 20.0;

/// The errors of reveal jobs, which end on another thread: `show` takes them into the status line.
struct Reveals {
    sender: Sender<String>,
    receiver: Receiver<String>,
}

impl Default for Reveals {
    fn default() -> Self {
        let (sender, receiver) = channel();
        Reveals { sender, receiver }
    }
}

#[derive(Default)]
pub(crate) struct State {
    /// How many ended jobs have been taken up as notices.
    told: u64,
    /// Jobs that have ended and not been dismissed, each with when it ended.
    notices: Vec<(Finished, f64)>,
    /// When each running job was first seen.
    started: Vec<(u64, f64)>,
    /// What was asked for while jobs ran and waits for them (opening another project, leaving).
    pub after: Option<(String, Value)>,
    /// What the reveal jobs report.
    reveals: Reveals,
}

/// The file a finished job is shown by: the one it wrote, or the first of several.
fn file_of(result: &Value) -> Option<&str> {
    result["path"].as_str().or_else(|| result["files"][0].as_str())
}

/// Carries the jobs on and shows the render-queue strip while there is a row, over the workspace
/// region `ui.max_rect()`.
pub(crate) fn show(app: &mut LoopcraftApp, ui: &mut egui::Ui) {
    app.session.poll_jobs();
    while let Ok(text) = app.jobs.reveals.receiver.try_recv() {
        app.status = text;
    }
    let now = app.now;
    let running = if app.session.jobs.busy() { app.session.jobs() } else { Vec::new() };
    let jobs = &app.session.jobs;
    let fresh = (jobs.ended - app.jobs.told).min(jobs.finished.len() as u64) as usize;
    app.jobs.told = jobs.ended;
    app.jobs.notices.extend(jobs.finished.iter().skip(jobs.finished.len() - fresh).map(|ended| (ended.clone(), now)));
    app.jobs.notices.retain(|(ended, at)| ended.result.is_err() || now - at < SHOWN_SECS);
    app.jobs.started.retain(|(id, _)| running.iter().any(|job| job.id == *id));
    if running.is_empty()
        && let Some((id, params)) = app.jobs.after.take()
    {
        app.invoke_with(&id, params);
    }
    if running.is_empty() && app.jobs.notices.is_empty() {
        return;
    }
    // A worker's progress shows as it goes, and where there are no threads a frame is what moves a job.
    if running.is_empty() {
        ui.ctx().request_repaint_after(std::time::Duration::from_secs(1));
    } else {
        ui.ctx().request_repaint();
    }

    let mut items = Vec::with_capacity(running.len() + app.jobs.notices.len());
    for job in &running {
        if !app.jobs.started.iter().any(|(id, _)| *id == job.id) {
            app.jobs.started.push((job.id, now));
        }
        let began = app.jobs.started.iter().find(|(id, _)| *id == job.id).map_or(now, |(_, began)| *began);
        let elapsed = (now - began).max(0.0) as u32;
        let percent = if job.stage == "Rendering" { format!(" {:.0}%", job.progress * 100.0) } else { String::new() };
        let detail = format!("{}{percent}  {}:{:02}", job.stage, elapsed / 60, elapsed % 60);
        items.push(
            RenderQueueItem::new(
                RenderItemId::new(job.id),
                job.label.clone(),
                "",
                "",
                RenderStatus::working(Some(job.progress.clamp(0.0, 1.0) as f32), detail),
            )
            .automation_key(format!("jobs.{}", job.id)),
        );
    }
    for (ended, _) in &app.jobs.notices {
        let id = RenderItemId::new(ended.id);
        let key = format!("jobs.done.{}", ended.id);
        items.push(match &ended.result {
            Ok(result) => {
                let file = file_of(result);
                let folder = file.and_then(|file| Path::new(file).parent()).map(|folder| folder.to_string_lossy().into_owned());
                let detail = result["warning"].as_str().map(str::to_string).or(folder).unwrap_or_default();
                RenderQueueItem::new(id, ended.label.clone(), detail, "", RenderStatus::Done).revealable(file.is_some()).automation_key(key)
            }
            Err(why) => RenderQueueItem::new(id, ended.label.clone(), "", "", RenderStatus::failed(why.clone(), None)).automation_key(key),
        });
    }

    let body = ui.max_rect();
    let out = RenderQueueList::new("Background jobs", &items, Bind::kept()).style(RenderQueueStyle::Strip).corner(body).show(ui);
    for event in out.events {
        match event {
            RenderQueueEvent::Cancel(id) => {
                if let Some(job) = running.iter().find(|job| RenderItemId::new(job.id) == id) {
                    let _ = app.session.cancel_jobs(Some(job.id));
                }
            }
            RenderQueueEvent::Reveal(id) => {
                let file = app
                    .jobs
                    .notices
                    .iter()
                    .find(|(ended, _)| RenderItemId::new(ended.id) == id)
                    .and_then(|(ended, _)| ended.result.as_ref().ok())
                    .and_then(file_of)
                    .map(PathBuf::from);
                if let Some(file) = file {
                    reveal(app, ui, &file);
                }
            }
            RenderQueueEvent::Remove(id) => app.jobs.notices.retain(|(ended, _)| RenderItemId::new(ended.id) != id),
            _ => {}
        }
    }
}

/// Shows `path` in the file manager as a job of the frame's host; an error comes back as
/// `Show in file manager: {e}` in the strip's state, and under an isolated scope nothing runs.
pub(crate) fn reveal(app: &mut LoopcraftApp, ui: &egui::Ui, path: &Path) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        // A test's state does not include the desktop: nothing may open a real file manager.
        if loopcraft_engine::scope::isolated() {
            return;
        }
        let path = path.to_path_buf();
        let sender = app.jobs.reveals.sender.clone();
        let ctx = ui.ctx().clone();
        let job: Box<dyn FnOnce() + Send> = Box::new(move || {
            if let Err(e) = craft::platform::open::reveal(&path) {
                let _ = sender.send(format!("Show in file manager: {e}"));
                ctx.request_repaint();
            }
        });
        match craft::ui::runtime::env::Env::of(ui).view().host() {
            Some(host) => host.jobs().spawn("reveal", job),
            None => craft::host::default_jobs().spawn("reveal", job),
        }
    }
    #[cfg(target_arch = "wasm32")]
    let _ = (app, ui, path);
}
