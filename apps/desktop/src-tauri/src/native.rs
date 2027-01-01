use super::*;
use std::{collections::HashSet, sync::Mutex};
use tauri::{
    Manager, Runtime,
    menu::{Menu, MenuItem},
    tray::TrayIconBuilder,
};
use tauri_plugin_autostart::ManagerExt;
use tauri_plugin_notification::NotificationExt;

#[derive(Default)]
pub(super) struct Notices(Mutex<Option<HashSet<String>>>);

impl Notices {
    fn changed(&self, ids: HashSet<String>) -> bool {
        let Ok(mut prior) = self.0.lock() else {
            return false;
        };
        let changed = prior
            .as_ref()
            .is_some_and(|previous| !ids.is_subset(previous));
        *prior = Some(ids);
        changed
    }
    pub(super) fn observe<R: Runtime>(
        &self,
        window: &tauri::Window<R>,
        board: &Board,
        enabled: bool,
    ) {
        if self.changed(board.notice_ids()) && enabled {
            let _ = window
                .notification()
                .builder()
                .title("Octryx")
                .body("Nova pendência na fila. Abra a central para revisar.")
                .show();
        }
    }
}

fn show<R: Runtime>(app: &tauri::AppHandle<R>, queue: bool) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
        if queue {
            // Nenhum dado da notificação pode escolher uma ação.
            let _ = window.eval("window.dispatchEvent(new Event('octryx-queue'))");
        }
    }
}

fn tray<R: Runtime>(app: &tauri::App<R>) -> tauri::Result<()> {
    let open = MenuItem::with_id(app, "open", "Abrir central", true, None::<&str>)?;
    let hide = MenuItem::with_id(app, "hide", "Ocultar janela", true, None::<&str>)?;
    let exit = MenuItem::with_id(app, "quit", "Sair do Desktop", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&open, &hide, &exit])?;
    let mut builder = TrayIconBuilder::new().tooltip("Octryx").menu(&menu);
    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone())
    }
    builder
        .on_menu_event(|app, event| match event.id().as_ref() {
            "open" => show(app, false),
            "hide" => {
                if let Some(w) = app.get_webview_window("main") {
                    let _ = w.hide();
                }
            }
            "quit" => app.exit(0),
            _ => {}
        })
        .build(app)?;
    Ok(())
}

pub(super) fn install<R: Runtime>(
    app: &mut tauri::App<R>,
) -> Result<(), Box<dyn std::error::Error>> {
    let handle = app.handle().clone();
    let _ = app.notification().on_action(move |_| show(&handle, true));
    if tray(app).is_err() {
        eprintln!("Bandeja indisponível. Use a janela da central.")
    }
    Ok(())
}

#[tauri::command]
pub(super) fn autostart<R: Runtime>(
    window: tauri::Window<R>,
    enabled: Option<bool>,
) -> Result<bool, Failure> {
    actions::operator(&window)?;
    let manager = window.autolaunch();
    if let Some(value) = enabled {
        octryx_client::settings::require_human().map_err(|_| Failure::Forbidden)?;
        if value {
            manager.enable()
        } else {
            manager.disable()
        }
        .map_err(|_| Failure::Configuration)?;
    }
    manager.is_enabled().map_err(|_| Failure::Configuration)
}

#[test]
fn notify_only_on_new_pending_ids() {
    let n = Notices::default();
    for (items, expected) in [
        (vec!["a"], false),
        (vec!["a"], false),
        (vec!["a", "b"], true),
        (vec!["b"], false),
        (vec![], false),
        (vec!["c"], true),
    ] {
        assert_eq!(
            n.changed(items.into_iter().map(str::to_owned).collect()),
            expected
        );
    }
}
