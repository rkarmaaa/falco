//! falco-ui: finestra Tauri. Non parla mai con Tailscale o i motori:
//! inoltra le chiamate JSON-RPC al core e ripubblica i suoi eventi.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod embed;
mod link;
mod volume;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use link::CoreLink;
use serde_json::Value;
use tauri::{Emitter, Manager, State, WebviewUrl, WebviewWindowBuilder};

/// Chiamata JSON-RPC verso il core.
#[tauri::command]
async fn rpc(
    link: State<'_, Arc<CoreLink>>,
    method: String,
    params: Option<Value>,
) -> Result<Value, falco_proto::ipc::RpcError> {
    link.call(&method, params.unwrap_or(Value::Null)).await
}

fn arg(name: &str) -> Option<String> {
    let args: Vec<String> = std::env::args().collect();
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1).cloned())
}

/// Sezione richiesta all'avvio (`--section host` dalla scorciatoia del core).
#[tauri::command]
fn initial_section() -> Option<String> {
    arg("--section")
}

/// Link `falco://` arrivato da macOS prima che la pagina fosse pronta.
#[derive(Default)]
struct OpenedLink {
    page_ready: AtomicBool,
    link: Mutex<Option<String>>,
}

/// Link di invito con cui è stata aperta la finestra (`falco://invite/…`): da argomento, o su
/// macOS dall'evento di sistema.
#[tauri::command]
fn initial_link(opened: State<'_, OpenedLink>) -> Option<String> {
    opened.page_ready.store(true, Ordering::Relaxed);
    opened.link.lock().ok().and_then(|mut l| l.take()).or_else(|| arg("--link"))
}

/// macOS consegna i link `falco://` all'app con un evento, non come argomento.
#[cfg(target_os = "macos")]
fn open_urls(app: &tauri::AppHandle, urls: &[tauri::Url]) {
    let Some(link) = urls.iter().find(|u| u.scheme() == "falco").map(ToString::to_string) else {
        return;
    };
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
    let opened = app.state::<OpenedLink>();
    if opened.page_ready.load(Ordering::Relaxed) {
        let _ = app.emit("ui://link", link);
    } else if let Ok(mut l) = opened.link.lock() {
        *l = Some(link);
    }
}

/// Il core è raggiungibile in questo momento?
#[tauri::command]
fn core_connected(link: State<'_, Arc<CoreLink>>) -> bool {
    link.is_connected()
}

/// Pulsantino sopra il flusso a schermo intero: finestra piccola, trasparente, sempre in primo piano.
/// Asincrono: su Windows creare una finestra da un comando sincrono la blocca. Uscendo dallo
/// schermo intero si nasconde e poi si riusa: distruggerla mentre gestisce il clic su «Esci da
/// schermo intero» a volte bloccava WebView2 (finestra bianca «Non risponde»).
#[tauri::command]
async fn pill(app: tauri::AppHandle, show: bool) -> Result<(), String> {
    let main = app.get_webview_window("main").ok_or("finestra principale assente")?;
    let monitor = main.current_monitor().map_err(|e| e.to_string())?;
    let (w, h) = (PILL_W, PILL_H);
    // In alto al centro dello schermo della finestra principale (coordinate logiche)
    let spot = monitor.map(|m| {
        let s = m.scale_factor();
        let x = f64::from(m.position().x) / s + (f64::from(m.size().width) / s - w) / 2.0;
        (x, f64::from(m.position().y) / s)
    });
    if let Some(win) = app.get_webview_window("pill") {
        if !show {
            return win.hide().map_err(|e| e.to_string());
        }
        win.set_size(tauri::LogicalSize::new(w, h)).map_err(|e| e.to_string())?;
        if let Some((x, y)) = spot {
            win.set_position(tauri::LogicalPosition::new(x, y)).map_err(|e| e.to_string())?;
        }
        return win.show().map_err(|e| e.to_string());
    }
    if !show {
        return Ok(());
    }
    let builder =
        WebviewWindowBuilder::new(&app, "pill", WebviewUrl::App("index.html#pill".into()))
            .title("Falco")
            .inner_size(w, h)
            .decorations(false)
            .transparent(true)
            .shadow(false)
            .resizable(false)
            // Figlia della finestra principale: sopra Falco (anche a schermo intero), mai sopra
            // le altre app, e si minimizza con lui
            .parent(&main)
            .map_err(|e| e.to_string())?
            .skip_taskbar(true)
            .focused(false);
    let builder = match spot {
        Some((x, y)) => builder.position(x, y),
        None => builder.center(),
    };
    builder.build().map(|_| ()).map_err(|e| e.to_string())
}

const PILL_W: f64 = 480.0;
/// Pulsantino visibile (con 12 px di margine dal bordo) e nascosto: una striscia di pochi pixel
/// sul bordo alto, che lo fa ricomparire quando ci arriva il cursore senza coprire lo stream.
const PILL_H: f64 = 68.0;
const PILL_STRIP_H: f64 = 6.0;

/// Nasconde o mostra il pulsantino ridimensionando la sua finestra.
#[tauri::command]
fn pill_collapse(app: tauri::AppHandle, collapsed: bool) -> Result<(), String> {
    let w = app.get_webview_window("pill").ok_or("pulsantino assente")?;
    let h = if collapsed { PILL_STRIP_H } else { PILL_H };
    w.set_size(tauri::LogicalSize::new(PILL_W, h)).map_err(|e| e.to_string())
}

/// Finestra delle notifiche sopra lo stream (coordinate logiche dello schermo): trasparente,
/// sempre in primo piano, grande quanto le notifiche. `show: false` la chiude.
#[tauri::command]
async fn toasts_window(
    app: tauri::AppHandle,
    show: bool,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
) -> Result<(), String> {
    // Come il pulsantino: nascosta e riusata, mai distrutta mentre è in uso
    let main = app.get_webview_window("main").ok_or("finestra principale assente")?;
    let existing = app.get_webview_window("toasts");
    if !show {
        if let Some(win) = existing {
            win.hide().map_err(|e| e.to_string())?;
        }
        return Ok(());
    }
    if let Some(win) = existing {
        win.set_size(tauri::LogicalSize::new(w, h)).map_err(|e| e.to_string())?;
        win.set_position(tauri::LogicalPosition::new(x, y)).map_err(|e| e.to_string())?;
        return win.show().map_err(|e| e.to_string());
    }
    WebviewWindowBuilder::new(&app, "toasts", WebviewUrl::App("index.html#toasts".into()))
        .title("Falco")
        .inner_size(w, h)
        .position(x, y)
        .decorations(false)
        .transparent(true)
        .shadow(false)
        .resizable(false)
        // Figlia della finestra principale, come il pulsantino: niente notifiche sopra le altre app
        .parent(&main)
        .map_err(|e| e.to_string())?
        .skip_taskbar(true)
        .focused(false)
        .build()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Azione scelta nel pulsantino: la esegue la finestra principale.
#[tauri::command]
fn pill_action(app: tauri::AppHandle, action: String) -> Result<(), String> {
    app.emit_to("main", "pill://action", action).map_err(|e| e.to_string())
}

fn main() {
    let app = tauri::Builder::default()
        // Prima della finestra: un link può arrivare già durante l'avvio
        .manage(OpenedLink::default())
        // Per primo: una seconda istanza passa i suoi argomenti a questa e si chiude
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            if let Some(w) = app.get_webview_window("main") {
                let _ = w.unminimize();
                let _ = w.show();
                let _ = w.set_focus();
            }
            let value = |name: &str| {
                args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
            };
            if let Some(link) = value("--link") {
                let _ = app.emit("ui://link", link);
            }
            if let Some(section) = value("--section") {
                let _ = app.emit("ui://section", section);
            }
        }))
        .plugin(tauri_plugin_clipboard_manager::init())
        // Dimensioni, posizione e «ingrandita» della finestra principale tra un avvio e l'altro.
        // Non lo schermo intero (solo durante uno stream), né pulsantino e notifiche
        .plugin(
            tauri_plugin_window_state::Builder::default()
                .with_state_flags(
                    tauri_plugin_window_state::StateFlags::SIZE
                        | tauri_plugin_window_state::StateFlags::POSITION
                        | tauri_plugin_window_state::StateFlags::MAXIMIZED,
                )
                .with_denylist(&["pill", "toasts"])
                .build(),
        )
        .setup(|app| {
            let link = Arc::new(CoreLink::default());
            app.manage(link.clone());
            app.manage(embed::Embedded::default());
            tauri::async_runtime::spawn(link::run(link, app.handle().clone()));
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            rpc,
            core_connected,
            initial_section,
            initial_link,
            pill,
            pill_action,
            embed::stream_attach,
            embed::stream_place,
            embed::stream_detach,
            embed::stream_focus,
            pill_collapse,
            toasts_window,
            embed::stream_stats,
            volume::stream_volume
        ])
        .build(tauri::generate_context!());
    match app {
        Ok(app) => app.run(|_app, _event| {
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Opened { urls } = &_event {
                open_urls(_app, urls);
            }
        }),
        Err(e) => {
            eprintln!("falco-ui: {e}");
            std::process::exit(1);
        }
    }
}
