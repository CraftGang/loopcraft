//! The File settings tool window: search folders, backups and where files go.

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::Arc;

use craft::behavior::{DisplayOrder, ItemSource};
use craft::host::PickRequest;
use craft::ui::buttons::Button;
use craft::ui::contract::{ActivateOn, Bind, CollectionEvent, Props as _, SelectMode, Show as _, ShowCollection as _, ShowContainer as _, clicked};
use craft::ui::form::{Field, FieldGroup};
use craft::ui::list::{List, ListRow};
use craft::ui::patterns::form_dialogs::{PathAction, PathRow, PathRowLook};
use craft::ui::runtime::env::Label;
use craft::ui::text::NumberField;
use egui::Ui;
use loopcraft_engine::{self as engine, library, workspace::Backup};
use serde_json::{Value, json};

use crate::dialogs::Then;
use crate::{FileDialog, LoopcraftApp};

/// The recovery intervals on offer, in seconds.
const EVERY: [u32; 6] = [5, 15, 30, 60, 120, 300];

/// The backup list, read again when it is a second old by `app.now` while the window shows: disk
/// state polled at production's rate.
#[derive(Default)]
pub(crate) struct State {
    /// When the list was read; `None` before the first read.
    read: Option<f64>,
    list: Arc<Vec<Backup>>,
}

/// Rows keyed by position.
struct Rows(usize);

impl DisplayOrder<usize> for Rows {
    fn len(&self) -> usize {
        self.0
    }

    fn key(&self, at: usize) -> usize {
        at
    }
}

impl ItemSource<usize> for Rows {}

/// What the body asks of the app once its controls are drawn.
#[derive(Default)]
struct Asks {
    commands: Vec<(&'static str, Value)>,
    reveal: Option<PathBuf>,
    add_folder: bool,
    restore: Option<String>,
}

/// The backup files, read again when the list is a second old.
fn backups(app: &mut LoopcraftApp) -> Arc<Vec<Backup>> {
    if app.file_settings.read.is_none_or(|read| app.now - read >= 1.0) {
        app.file_settings.list = Arc::new(engine::workspace::backups());
        app.file_settings.read = Some(app.now);
    }
    app.file_settings.list.clone()
}

/// The text of a folder, empty when there is none.
fn text(path: &Option<PathBuf>) -> String {
    path.as_ref().map(|path| path.to_string_lossy().into_owned()).unwrap_or_default()
}

/// The File settings tool-window body: `Location` rows, number fields with formatted text,
/// search folders and backups lists.
pub(crate) fn body(app: &mut LoopcraftApp, ui: &mut Ui) {
    let prefs = app.session.prefs();
    let keep = prefs.workspace.backups_keep;
    let secs = prefs.autosave_secs;
    let backup_set = !prefs.workspace.backup_folder.is_empty();
    let data = engine::workspace::data_folder();
    let backup = engine::workspace::backup_folder();
    let folders = library::folders();
    let saved = backups(app);
    let mut ask = Asks::default();
    let removed: RefCell<Vec<String>> = RefCell::new(Vec::new());

    FieldGroup::new("File settings").show(ui, |ui, _| {
        Field::new("User data").show(ui, |ui, _| {
            let actions = if text(&data).is_empty() { Vec::new() } else { vec![PathAction::Open] };
            let row = PathRow::new("User data", Bind::given(text(&data)))
                .look(PathRowLook::Location)
                .placeholder("Not available")
                .actions(actions)
                .automation_key("files.data")
                .show(ui);
            if row.action == Some(PathAction::Open) {
                ask.reveal = data.clone();
            }
        });

        Field::new("Backup folder").show(ui, |ui, _| {
            let mut actions = Vec::new();
            if !text(&backup).is_empty() {
                actions.push(PathAction::Open);
            }
            if backup_set {
                actions.push(PathAction::Reset);
            }
            let row = PathRow::new("Backup folder", Bind::given(text(&backup)))
                .look(PathRowLook::Location)
                .placeholder("Not available")
                .actions(actions)
                .pick(PickRequest::folder("backups").title("Backup folder"))
                .button("Choose…")
                .automation_key("files.backup")
                .show(ui);
            if let Some(path) = row.picked {
                ask.commands.push(("options.set", json!({"backup_folder": path})));
            }
            match row.action {
                Some(PathAction::Open) => ask.reveal = backup.clone(),
                Some(PathAction::Reset) => ask.commands.push(("options.set", json!({"backup_folder": ""}))),
                _ => {}
            }
        });

        Field::new("Backups kept").show(ui, |ui, _| {
            let out = NumberField::new("Backups kept", Bind::given(Some(f64::from(keep))))
                .range(0.0..=f64::from(engine::workspace::MAX_BACKUPS))
                .format(|n| if n < 1.0 { "None".to_string() } else { format!("{} of each project", n.round() as u32) })
                .automation_key("files.keep")
                .show(ui);
            if let Some(Some(n)) = out.edit.events.committed() {
                ask.commands.push(("options.set", json!({"backups_keep": n.round() as u32})));
            }
        });

        Field::new("Recovery copy").show(ui, |ui, _| {
            let last = EVERY.len() - 1;
            let out = NumberField::new("Recovery copy", Bind::given(Some(f64::from(secs))))
                .range(f64::from(EVERY[0])..=f64::from(EVERY[last]))
                .stepper(|value, direction, _| {
                    let at = EVERY.iter().position(|s| f64::from(*s) >= value).unwrap_or(last);
                    f64::from(EVERY[at.saturating_add_signed(direction as isize).min(last)])
                })
                .format(|n| {
                    let n = n.round() as u32;
                    if n < 60 { format!("Every {n} seconds") } else { format!("Every {} min", n / 60) }
                })
                .automation_key("files.autosave")
                .show(ui);
            if let Some(Some(n)) = out.edit.events.committed() {
                ask.commands.push(("options.set", json!({"autosave_secs": n.round() as u32})));
            }
        });

        Field::new("Search folders").show(ui, |ui, _| {
            let removed = &removed;
            let out = List::<usize>::new("Search folders").empty("No folders yet.").natural_height(true).select(SelectMode::None).show_items(
                ui,
                &Rows(folders.len()),
                &mut |key, _| {
                    let path = folders.get(*key).cloned().unwrap_or_default();
                    let target = path.clone();
                    ListRow::new(path)
                        .trailing_field(Button::new("Remove"), move |button| {
                            if clicked(&button) {
                                removed.borrow_mut().push(target);
                            }
                        })
                        .trailing_key(format!("files.folder{key}.remove"))
                },
            );
            let _ = out;
        });
        Field::new(Label::Empty).show(ui, |ui, _| {
            let add = Button::new("Add folder…").automation_key("files.folders.add").show(ui);
            if clicked(&add) {
                ask.add_folder = true;
            }
        });

        Field::new("Backups, newest first").show(ui, |ui, _| {
            let out = List::<usize>::new("Backups")
                .empty("None yet: each save keeps the version it replaces.")
                .natural_height(true)
                .select(SelectMode::Single)
                .selection(Bind::kept())
                .activate(ActivateOn::Click)
                .show_items(ui, &Rows(saved.len()), &mut |key, _| {
                    let Some(backup) = saved.get(*key) else { return ListRow::new("") };
                    let when =
                        backup.saved.split_once(' ').map_or_else(|| backup.saved.clone(), |(date, time)| format!("{date}  {} UTC", time.replace('-', ":")));
                    ListRow::new(backup.project.clone()).trailing(when).automation_key(format!("files.backup{key}"))
                });
            for event in out.events {
                // Opening one throws the open project away: unsaved work is asked about first.
                if let CollectionEvent::Activate(key) = event
                    && let Some(backup) = saved.get(key)
                {
                    ask.restore = Some(backup.name.clone());
                }
            }
        });
    });

    for (id, params) in ask.commands {
        app.exec(id, params);
    }
    for path in removed.into_inner() {
        app.exec("browser.removeFolder", json!({"path": path}));
    }
    if ask.add_folder {
        app.pick(FileDialog::ExportFolder, Then::Run("browser.addFolder", json!({}), false));
    }
    if let Some(name) = ask.restore {
        app.invoke_with("file.restoreBackup", json!({"name": name}));
    }
    if let Some(path) = ask.reveal {
        crate::jobs::reveal(app, ui, &path);
    }
}
