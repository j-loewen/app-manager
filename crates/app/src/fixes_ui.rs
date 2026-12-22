//! Settings → Import: shows what a fixes file would change, then imports
//! the apps the user keeps checked.

use crate::{FixItem, FixesState, MainWindow, SettingsState, show_notice};
use am_core::db::Export;
use am_core::fixes::{Change, FixChange};
use am_sources::engine::Engine;
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::cell::RefCell;
use std::collections::HashSet;
use std::sync::Arc;

struct Pending {
    data: Export,
    changes: Vec<FixChange>,
}

thread_local! {
    static PENDING: RefCell<Option<Pending>> = const { RefCell::new(None) };
}

/// "3 new, 2 changed, 5 already the same."
pub fn summary(changes: &[FixChange]) -> String {
    let count = |c: Change| changes.iter().filter(|x| x.change == c).count();
    let (new, changed, same) = (count(Change::New), count(Change::Changed), count(Change::Same));
    if new + changed == 0 {
        return "Everything in this file is already the same here.".into();
    }
    let mut parts = Vec::new();
    if new > 0 {
        parts.push(format!("{new} new"));
    }
    if changed > 0 {
        parts.push(format!("{changed} changed"));
    }
    if same > 0 {
        parts.push(format!("{same} already the same"));
    }
    format!("{}. Only the checked apps are imported.", parts.join(", "))
}

fn item(c: &FixChange) -> FixItem {
    FixItem {
        name: c.name.as_str().into(),
        change: match c.change {
            Change::New => "New",
            Change::Changed => "Changed",
            Change::Same => "Same",
        }
        .into(),
        details: c.details.join("\n").into(),
        warning: c.warning.clone().unwrap_or_default().into(),
        // Entries that would run a command are only imported on purpose.
        selected: c.change != Change::Same && c.warning.is_none(),
    }
}

fn count_chosen(fs: &FixesState) {
    fs.set_chosen(fs.get_items().iter().filter(|i| i.selected).count() as i32);
}

pub fn wire(ui: &MainWindow, engine: &Arc<Engine>, rt: &tokio::runtime::Handle) {
    let (eng, weak) = (engine.clone(), ui.as_weak());
    ui.global::<SettingsState>().on_import_data(move || {
        let Some(ui) = weak.upgrade() else { return };
        let Some(path) = rfd::FileDialog::new().add_filter("JSON", &["json"]).pick_file() else { return };
        match eng.preview_import(&path) {
            Ok((data, changes)) => {
                let fs = ui.global::<FixesState>();
                fs.set_file(path.display().to_string().into());
                fs.set_summary(summary(&changes).into());
                fs.set_items(ModelRc::new(VecModel::from(changes.iter().map(item).collect::<Vec<_>>())));
                count_chosen(&fs);
                PENDING.with(|p| *p.borrow_mut() = Some(Pending { data, changes }));
                fs.set_open(true);
            }
            Err(e) => show_notice(&ui, &format!("Import failed: {e:#}"), true),
        }
    });

    let weak = ui.as_weak();
    ui.global::<FixesState>().on_toggle(move |index| {
        let Some(ui) = weak.upgrade() else { return };
        let fs = ui.global::<FixesState>();
        let items = fs.get_items();
        if let Some(mut row) = items.row_data(index as usize) {
            row.selected = !row.selected;
            items.set_row_data(index as usize, row);
        }
        count_chosen(&fs);
    });

    let (eng, h, weak) = (engine.clone(), rt.clone(), ui.as_weak());
    ui.global::<FixesState>().on_confirm(move || {
        let Some(ui) = weak.upgrade() else { return };
        let fs = ui.global::<FixesState>();
        let Some(pending) = PENDING.with(|p| p.borrow_mut().take()) else { return };
        let chosen: HashSet<String> = fs
            .get_items()
            .iter()
            .zip(&pending.changes)
            .filter(|(row, _)| row.selected)
            .map(|(_, c)| c.fingerprint.clone())
            .collect();
        fs.set_open(false);
        let (eng, weak) = (eng.clone(), weak.clone());
        h.spawn(async move {
            let result = eng.import_fixes(pending.data, chosen).await;
            let _ = weak.upgrade_in_event_loop(move |ui| match result {
                Ok(n) => show_notice(&ui, &format!("Imported the fixes of {}.", crate::apps(n)), false),
                Err(e) => show_notice(&ui, &format!("Import failed: {e:#}"), true),
            });
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(change: Change, warning: Option<&str>) -> FixChange {
        FixChange {
            fingerprint: "fp".into(),
            name: "App".into(),
            change,
            details: vec!["Hidden: yes".into()],
            warning: warning.map(String::from),
        }
    }

    #[test]
    fn summary_and_default_choice() {
        let changes = [change(Change::New, None), change(Change::Changed, None), change(Change::Same, None)];
        assert_eq!(summary(&changes), "1 new, 1 changed, 1 already the same. Only the checked apps are imported.");
        assert_eq!(summary(&changes[2..]), "Everything in this file is already the same here.");
        assert!(item(&changes[0]).selected);
        assert!(!item(&changes[2]).selected);
        assert!(!item(&change(Change::New, Some("Runs calc.exe"))).selected, "commands are opt-in");
    }
}
