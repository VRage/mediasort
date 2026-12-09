//! Windows desktop shell: tray icon, WebView2 window with drag & drop, single instance.
//!
//! The first instance runs the web server (and the watcher) in-process; later starts
//! (`mediasortw open <path>` from the Explorer context menu) hand their request to it over HTTP.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use clap::Parser;
use mediasort_desktop::{Args, Command, Instance, absolute, base_url, icon_rgba, request_for};
use mediasort_infra::settings;
use mediasort_web::{AppState, OpenRequest};
use tao::dpi::LogicalSize;
use tao::event::{Event, StartCause, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy, EventLoopWindowTarget};
use tao::window::{Window, WindowBuilder};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use wry::{DragDropEvent, WebContext, WebView, WebViewBuilder};

enum UserEvent {
    Open(OpenRequest),
    Tray(TrayIconEvent),
    Menu(MenuEvent),
    Dragging(bool),
    Dropped(Vec<String>),
    Error(String),
}

pub fn main() -> Result<()> {
    let args = Args::try_parse().map_err(|e| anyhow!("{e}"))?;
    let config = args
        .config
        .clone()
        .unwrap_or_else(settings::default_config_path);
    let current = settings::load(&config)?;
    let listen: SocketAddr = current.web.listen.parse().with_context(|| {
        format!(
            "invalid web.listen '{}' in {}",
            current.web.listen,
            config.display()
        )
    })?;
    let request = request_for(args.command.as_ref());

    match std::net::TcpListener::bind(listen) {
        Ok(listener) => {
            if let Some(Command::WatchAdd { folder }) = &args.command {
                settings::add_watch_folder(&config, &absolute(folder))?;
            }
            run(listener, config, listen, request)
        }
        Err(bind_error) => {
            let instance = Instance::new(listen, &current.web.password);
            if !instance.is_running() {
                bail!(
                    "Cannot listen on {listen}: {bind_error}\n\nAnother program uses this port. Change web.listen in {}.",
                    config.display()
                );
            }
            forward(
                &instance,
                args.command.as_ref(),
                request.unwrap_or_default(),
            )
        }
    }
}

/// Hands a request to the instance that is already running.
fn forward(instance: &Instance, command: Option<&Command>, request: OpenRequest) -> Result<()> {
    if let Some(Command::WatchAdd { folder }) = command {
        // The running instance starts watching it right away.
        instance.add_folder(&absolute(folder))?;
    }
    if !instance.open(&request)? {
        // `mediasort serve` without a window: use the browser.
        open_url(&format!("{}/#{}", instance.base(), request.hash()));
    }
    Ok(())
}

fn run(
    listener: std::net::TcpListener,
    config: PathBuf,
    listen: SocketAddr,
    initial: Option<OpenRequest>,
) -> Result<()> {
    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();

    let state = AppState::new(config.clone());
    let opener_proxy = proxy.clone();
    state.set_opener(Arc::new(move |request| {
        let _ = opener_proxy.send_event(UserEvent::Open(request));
    }));

    // Web server (and the enabled watched folders) on its own thread.
    let start_watcher = settings::load(&config)?
        .watch_folders()
        .iter()
        .any(|w| w.enabled);
    listener.set_nonblocking(true)?;
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let server_state = state.clone();
    let server = std::thread::spawn(move || -> std::io::Result<()> {
        let runtime = tokio::runtime::Runtime::new()?;
        runtime.block_on(async move {
            let listener = tokio::net::TcpListener::from_std(listener)?;
            mediasort_web::serve_on(listener, server_state, start_watcher, async {
                let _ = stop_rx.await;
            })
            .await
        })
    });

    let menu = Menu::new();
    let open_item = MenuItem::new("Open mediasort", true, None);
    let watch_item = MenuItem::new("Start watcher", true, None);
    let quit_item = MenuItem::new("Quit", true, None);
    menu.append_items(&[
        &open_item,
        &watch_item,
        &PredefinedMenuItem::separator(),
        &quit_item,
    ])?;
    let tray_proxy = proxy.clone();
    TrayIconEvent::set_event_handler(Some(move |e| {
        let _ = tray_proxy.send_event(UserEvent::Tray(e));
    }));
    let menu_proxy = proxy.clone();
    MenuEvent::set_event_handler(Some(move |e| {
        let _ = menu_proxy.send_event(UserEvent::Menu(e));
    }));

    let base = base_url(listen);
    let data_dir = webview_data_dir();
    let mut web_context = WebContext::new(data_dir);
    let mut menu = Some(menu);
    let mut initial = initial;
    let mut tray: Option<TrayIcon> = None;
    let mut window: Option<(Window, WebView)> = None;
    let mut shown: Option<(bool, String)> = None;
    let mut stop_tx = Some(stop_tx);
    let mut server = Some(server);

    event_loop.run(move |event, target, control_flow| {
        *control_flow = ControlFlow::WaitUntil(Instant::now() + Duration::from_secs(2));
        let mut show = |request: Option<&OpenRequest>, window: &mut Option<(Window, WebView)>| {
            if let Err(e) = show_window(window, target, &mut web_context, &proxy, &base, request) {
                error_box(&format!("Cannot open the window: {e:#}"));
            }
        };

        match event {
            Event::NewEvents(StartCause::Init) => {
                match build_tray(menu.take().expect("menu")) {
                    Ok(t) => tray = Some(t),
                    Err(e) => error_box(&format!("Cannot create the tray icon: {e:#}")),
                }
                if let Some(request) = initial.take() {
                    show(Some(&request), &mut window);
                }
            }
            Event::UserEvent(UserEvent::Open(request)) => show(Some(&request), &mut window),
            Event::UserEvent(UserEvent::Tray(TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            })) => show(None, &mut window),
            Event::UserEvent(UserEvent::Menu(e)) => {
                if e.id == *open_item.id() {
                    show(None, &mut window);
                } else if e.id == *watch_item.id() {
                    toggle_watcher(state.clone(), config.clone(), proxy.clone());
                } else if e.id == *quit_item.id() {
                    if let Some((w, _)) = &window {
                        w.set_visible(false);
                    }
                    tray = None;
                    if let Some(tx) = stop_tx.take() {
                        let _ = tx.send(());
                    }
                    // Lets the watcher finish the file it is moving.
                    if let Some(handle) = server.take() {
                        let _ = handle.join();
                    }
                    *control_flow = ControlFlow::Exit;
                    return;
                }
            }
            Event::UserEvent(UserEvent::Dragging(on)) => {
                eval(&window, &format!("mediasortDragging({on})"));
            }
            Event::UserEvent(UserEvent::Dropped(paths)) => {
                let json = serde_json::to_string(&paths).unwrap_or_else(|_| "[]".into());
                eval(
                    &window,
                    &format!("mediasortDragging(false); mediasortAddPaths({json}, false)"),
                );
            }
            Event::UserEvent(UserEvent::Error(message)) => error_box(&message),
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                // Keep running in the tray.
                if let Some((w, _)) = &window {
                    w.set_visible(false);
                }
            }
            _ => {}
        }

        if let Some(tray) = &tray {
            let count = state.watcher.running_count();
            let tooltip = if count > 0 {
                format!("mediasort – watching {count} folder(s)")
            } else {
                "mediasort – watcher off".to_string()
            };
            let now = (count > 0, tooltip);
            if shown.as_ref() != Some(&now) {
                let _ =
                    tray.set_icon(tray_icon::Icon::from_rgba(icon_rgba(32, now.0), 32, 32).ok());
                let _ = tray.set_tooltip(Some(&now.1));
                watch_item.set_text(if now.0 {
                    "Stop watcher"
                } else {
                    "Start watcher"
                });
                shown = Some(now);
            }
        }
    })
}

fn build_tray(menu: Menu) -> Result<TrayIcon> {
    Ok(TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .with_tooltip("mediasort")
        .with_icon(tray_icon::Icon::from_rgba(icon_rgba(32, false), 32, 32)?)
        .build()?)
}

/// Starts or stops the watcher off the UI thread (stopping waits for the current file).
fn toggle_watcher(state: Arc<AppState>, config: PathBuf, proxy: EventLoopProxy<UserEvent>) {
    std::thread::spawn(move || {
        if state.watcher.running_count() > 0 {
            state.watcher.stop_all();
            return;
        }
        let result = settings::load(&config)
            .map_err(|e| e.to_string())
            .and_then(|s| state.watcher.start_all(&s, Some(&config)));
        if let Err(e) = result {
            let _ = proxy.send_event(UserEvent::Error(format!(
                "The watcher could not be started: {e}"
            )));
        }
        // Wakes the event loop so the tray shows the new state at once.
        let _ = proxy.send_event(UserEvent::Dragging(false));
    });
}

fn show_window(
    window: &mut Option<(Window, WebView)>,
    target: &EventLoopWindowTarget<UserEvent>,
    web_context: &mut WebContext,
    proxy: &EventLoopProxy<UserEvent>,
    base: &str,
    request: Option<&OpenRequest>,
) -> Result<()> {
    if let Some((w, webview)) = window.as_ref() {
        if let Some(request) = request {
            let hash = serde_json::to_string(&format!("#{}", request.hash()))?;
            webview.evaluate_script(&format!(
                "if (location.hash === {hash}) openFromHash(); else location.hash = {hash};"
            ))?;
        }
        w.set_visible(true);
        w.set_minimized(false);
        w.set_focus();
        return Ok(());
    }

    let w = WindowBuilder::new()
        .with_title("mediasort")
        .with_inner_size(LogicalSize::new(1100.0, 820.0))
        .with_window_icon(tao::window::Icon::from_rgba(icon_rgba(32, true), 32, 32).ok())
        .build(target)?;
    let hash = request
        .map(OpenRequest::hash)
        .unwrap_or_else(|| "watch".into());
    let drop_proxy = proxy.clone();
    let webview = WebViewBuilder::new_with_web_context(web_context)
        .with_url(format!("{base}/#{hash}"))
        .with_drag_drop_handler(move |event| {
            let message = match event {
                DragDropEvent::Enter { .. } => Some(UserEvent::Dragging(true)),
                DragDropEvent::Leave => Some(UserEvent::Dragging(false)),
                DragDropEvent::Drop { paths, .. } => Some(UserEvent::Dropped(
                    paths.iter().map(|p| p.display().to_string()).collect(),
                )),
                _ => None,
            };
            if let Some(message) = message {
                let _ = drop_proxy.send_event(message);
            }
            true
        })
        .build(&w)?;
    w.set_focus();
    *window = Some((w, webview));
    Ok(())
}

fn eval(window: &Option<(Window, WebView)>, script: &str) {
    if let Some((_, webview)) = window {
        let _ = webview.evaluate_script(script);
    }
}

/// `%LOCALAPPDATA%\mediasort\webview` (WebView2 would otherwise write next to the exe).
fn webview_data_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|d| Path::new(&d).join("mediasort").join("webview"))
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn error_box(message: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
    let (text, title) = (wide(message), wide("mediasort"));
    // SAFETY: both strings are NUL-terminated UTF-16 buffers that outlive the call.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_ICONERROR,
        );
    }
}

fn open_url(url: &str) {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let (verb, target) = (wide("open"), wide(url));
    // SAFETY: NUL-terminated UTF-16 buffers that outlive the call; null pointers are allowed
    // for the window, parameters and directory.
    unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            target.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        );
    }
}
