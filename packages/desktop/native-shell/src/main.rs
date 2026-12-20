#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

mod launcher;

use std::env;
use std::fs::{File, TryLockError};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use nsh_core::desktop::{TitleBarOptions, TitleBarStyle, WindowAttributes};
use nsh_core::element::desktop::{current_window, on_reopen};
use nsh_core::element::desktop::{on_quit_request, quit, title_bar, window as app_window};
use nsh_core::notifications::{Notification, NotificationPermission};
use nsh_core::prelude::*;
#[cfg(target_os = "linux")]
use nsh_platform_linux as platform;
#[cfg(target_os = "macos")]
use nsh_platform_macos as platform;
#[cfg(target_os = "windows")]
use nsh_platform_windows as platform;
use rfd::{FileDialog, MessageButtons, MessageDialog, MessageDialogResult};

static INSTALL: AtomicBool = AtomicBool::new(false);
static PAGE: OnceLock<String> = OnceLock::new();

const TITLE_HEIGHT: f32 = 44.0;

// The WebView owns its pointer events. Only the two gaps between toolbar
// controls should hit Native Shell's draggable views.
fn drag_edges(message: &str) -> Option<[u16; 4]> {
    let mut fields = message.strip_prefix("titlebar:")?.split(',');
    let mut edges = [0; 4];
    for edge in &mut edges {
        *edge = fields.next()?.parse().ok()?;
    }
    (fields.next().is_none() && edges.is_sorted()).then_some(edges)
}

fn open_pane(message: &str) {
    let (Some(page), Ok([key, title])) = (PAGE.get(), serde_json::from_str::<[String; 2]>(message))
    else {
        return;
    };
    // Only the service can issue a one-use pane on the existing loopback origin.
    let Some((origin, _)) = page.rsplit_once('/') else {
        return;
    };
    if key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
        return;
    }
    let url = format!("{origin}/{key}");
    nsh_core::element::desktop::open_window(
        app_window()
            .id(format!("pane-{key}"))
            .title(title)
            .default_size(size(px(920.), px(640.)))
            .content(move || {
                let pane = current_window();
                web_view(url.clone())
                    .allow_navigation(["127.0.0.1"])
                    .incognito(true)
                    .on_message(move |message: &str| {
                        if message == "close" {
                            pane.close();
                        }
                        if let Some(path) = message.strip_prefix("reveal:") {
                            let answer = reveal_path(PathBuf::from(path));
                            spawn(async move {
                                if let Err(error) = answer.await {
                                    eprintln!("Cannot reveal item: {error}");
                                }
                            });
                        }
                    })
                    .flex_1()
            }),
    );
}

#[component]
fn Desktop() -> impl IntoElement {
    let web = element_ref();
    let request = move || {
        // A failed bootstrap has no renderer to answer an unsaved-edit check.
        web.inject_java_script(
            "if (window.crab) window.dispatchEvent(new Event('crab:close-request')); else window.nsh.postMessage('close')",
        );
    };
    on_quit_request(request);
    let mut bar = TitleBarOptions::default();
    bar.style = TitleBarStyle::Hidden;
    bar.height = Some(px(TITLE_HEIGHT));
    let mut attributes = WindowAttributes::default();
    attributes.title_bar = Some(bar);
    attributes.close_on_press = Some(false);
    app_window()
        .id("main")
        .attributes(attributes)
        .content(move || {
            let window = current_window();
            let launcher = launcher::Launcher::install(web, request);
            let reopen = window.clone();
            on_reopen(move || reopen.focus());
            let target = window.clone();
            spawn(async move {
                loop {
                    let id = next_notification_press().await;
                    target.focus();
                    // A system notification id is data, never executable script.
                    let encoded = serde_json::Value::String(id);
                    web.inject_java_script(format!(
                        "window.dispatchEvent(new CustomEvent('crab:term-activate-tab',{{detail:{encoded}}}))"
                    ));
                }
            });
            let wake = std::cell::Cell::new(wake_count());
            effect(move || {
                let count = wake_count();
                if wake.replace(count) != count {
                    web.inject_java_script("window.dispatchEvent(new Event('crab:wake'))");
                }
            });
            // Subscribe through Native Shell once the page can receive the initial route.
            let loaded = signal(false);
            effect(move || {
                if loaded.get() {
                    let route = network();
                    let pause = !route.online() || route.expensive || route.constrained;
                    web.inject_java_script(format!(
                        "window.crabPauseHydration={pause};window.dispatchEvent(new Event('crab:network'))"
                    ));
                }
            });
            let edges = signal([0u16; 4]);
            let drag = move |i: usize| {
                view()
                    .absolute()
                    .top(px(0.0))
                    .left(move || Length::from(px(f32::from(edges.get()[i]))))
                    .w(move || {
                        let bounds = edges.get();
                        Length::from(px(f32::from(bounds[i + 1] - bounds[i])))
                    })
                    .h(px(TITLE_HEIGHT))
                    .window_drag(true)
            };
            effect(move || {
                if loaded.get() {
                    let area = title_bar();
                    web.inject_java_script(format!(
                        "document.documentElement.style.setProperty('--caption-left','{}px');\
                         document.documentElement.style.setProperty('--caption-right','{}px')",
                        area.left.0, area.right.0
                    ));
                }
            });
            let page = web_view(PAGE.get().cloned().unwrap_or_default())
                .allow_navigation(["127.0.0.1"])
                .incognito(true)
                .element_ref(&web)
                .on_load_start(move |_: &WebNavigation| {
                    loaded.set(false);
                    edges.set([0; 4]);
                })
                .on_load(move |_: &WebNavigation| loaded.set(true))
                .on_message(move |message: &str| {
                    if let Some(payload) = message.strip_prefix("detach:") {
                        open_pane(payload);
                        return;
                    }
                    if let Some(bounds) = drag_edges(message) {
                        edges.set(bounds);
                        return;
                    }
                    if launcher.message(message) { return; }
                    if message == "focus" {
                        window.focus();
                        return;
                    }
                    if let Some(path) = message.strip_prefix("reveal:") {
                        let answer = reveal_path(PathBuf::from(path));
                        spawn(async move {
                            if let Err(error) = answer.await {
                                eprintln!("Cannot reveal item: {error}");
                                web.inject_java_script("window.dispatchEvent(new Event('crab:reveal-failed'))");
                            }
                        });
                        return;
                    }
                    if let Some(payload) = message.strip_prefix("notify:") {
                        if let Ok([id, title, body]) = serde_json::from_str::<[String; 3]>(payload) {
                            spawn(async move {
                                if request_notification_permission().await == NotificationPermission::Granted {
                                    let notification = Notification::new(id, title, body).silent(true);
                                    if !show_notification(notification).await {
                                        eprintln!("Could not deliver terminal notification");
                                    }
                                }
                            });
                        }
                        return;
                    }
                    let install = message.starts_with("install:");
                    let message = message.strip_prefix("install:").unwrap_or(message);
                    if message == "close"
                        || (message == "save-failed"
                            && confirm(
                                "Could not save your session. Quit and discard unsaved changes?",
                            ))
                        || (message == "unsaved" && confirm("Discard unsaved edits and quit Crab?"))
                    {
                        INSTALL.store(install, Ordering::Relaxed);
                        quit();
                    }
                })
                .flex_1();
            view().flex_1().child(page).child(drag(0)).child(drag(2))
        })
}

fn confirm(message: &str) -> bool {
    MessageDialog::new()
        .set_title("Crab")
        .set_description(message)
        .set_buttons(MessageButtons::YesNo)
        .show()
        == MessageDialogResult::Yes
}

// Native file dialogs must own the main thread. Each request runs here in
// its own short-lived process so the webview can continue servicing events.
fn action(kind: &str, value: &str) -> io::Result<()> {
    match kind {
        "folder" | "file" => {
            let dialog = FileDialog::new().set_title(value);
            let selected = if kind == "folder" {
                dialog.pick_folder()
            } else {
                dialog.pick_file()
            };
            if let Some(path) = selected {
                io::stdout().write_all(path.as_os_str().as_encoded_bytes())?;
            }
        }
        "confirm" => print!("{}", confirm(value)),
        "error" => {
            MessageDialog::new()
                .set_title("Crab")
                .set_description(value)
                .show();
        }
        #[cfg(target_os = "macos")]
        "swap" => {
            // Exchange the verified sibling bundle atomically. A crash between
            // two ordinary renames would leave the installed path missing.
            let exe = env::current_exe()?;
            let app = exe
                .ancestors()
                .nth(3)
                .ok_or_else(|| io::Error::other("Missing bundle"))?;
            let staged = Path::new(value);
            let sibling = staged.parent().filter(|dir| {
                dir.parent() == app.parent()
                    && dir
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.starts_with(".crab-update-"))
            });
            if !exe.ends_with("Contents/MacOS/Crab")
                || app.extension().is_none_or(|ext| ext != "app")
                || sibling.is_none()
                || !staged.ends_with("Crab.app")
                || staged.canonicalize()? != staged
                || !staged.join("Contents/MacOS/Crab").is_file()
            {
                return Err(io::Error::other("Invalid staged Crab bundle"));
            }
            let from = std::ffi::CString::new(app.as_os_str().as_encoded_bytes())?;
            let to = std::ffi::CString::new(value)?;
            // SAFETY: Both paths are NUL-terminated and live through the call.
            if unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_SWAP) } != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        "open" => open::that(value)?,
        "trash" => trash::delete(value).map_err(io::Error::other)?,
        _ => return Err(io::Error::other("Unknown desktop action")),
    }
    Ok(())
}

fn resources(executable: &Path) -> io::Result<PathBuf> {
    let dir = executable
        .parent()
        .ok_or_else(|| io::Error::other("Missing application directory"))?;
    if cfg!(target_os = "macos") {
        dir.join("../Resources").canonicalize()
    } else {
        dir.join("resources").canonicalize()
    }
}

fn launch() -> io::Result<ExitCode> {
    let mut args = env::args().skip(1);
    if let Some(kind) = args
        .next()
        .and_then(|arg| arg.strip_prefix("--desktop-").map(str::to_owned))
    {
        action(
            &kind,
            &args
                .next()
                .ok_or_else(|| io::Error::other("Missing argument"))?,
        )?;
        return Ok(ExitCode::SUCCESS);
    }
    let executable = env::current_exe()?;
    let root = resources(&executable)?;
    let profile = env::args_os()
        .find_map(|arg| {
            arg.to_str()?
                .strip_prefix("--user-data-dir=")
                .map(PathBuf::from)
        })
        .or_else(|| env::home_dir().map(|dir| dir.join(".crab/desktop/native")))
        .ok_or_else(|| io::Error::other("Cannot locate Crab profile"))?;
    std::fs::create_dir_all(&profile)?;
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(profile.join("instance.lock"))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(TryLockError::Error(error)) => return Err(error),
        Err(TryLockError::WouldBlock) => {
            // Only the owner starts services. A persistent request also covers
            // a second launch before the first WebView has connected.
            match File::create_new(profile.join("activate")) {
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
            return Ok(ExitCode::SUCCESS);
        }
    }

    let mut service = Command::new(root.join(format!("node{}", env::consts::EXE_SUFFIX)))
        .arg(root.join("dist-services/main.cjs"))
        .arg(&executable)
        .arg(profile.canonicalize()?)
        .args(env::args_os().skip(1))
        .env_remove("NODE_OPTIONS")
        .env_remove("NODE_PATH")
        .current_dir(&root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let stdout = service
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("Missing startup pipe"))?;
    let mut reader = BufReader::new(stdout);
    let mut url = String::new();
    reader.read_line(&mut url)?;
    if !url.starts_with("http://127.0.0.1:") {
        return Err(io::Error::other("Crab services failed to start"));
    }
    PAGE.set(url.trim_end().to_owned())
        .map_err(|_| io::Error::other("Window already initialized"))?;
    std::thread::spawn(move || io::copy(&mut reader, &mut io::stderr()));
    let code = platform::run_app(
        platform::AppSource::Rust(platform::Root::of::<Desktop>()),
        platform::AppOptions {
            title: "Crab".to_owned(),
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            app_id: "dev.crab.desktop".to_owned(),
            size: (1280, 820),
            ..Default::default()
        },
    );
    // EOF alone also occurs after a crash. Authorize installation only after
    // the renderer saved its state and the user accepted any discard prompt.
    let installing = INSTALL.load(Ordering::Relaxed);
    if let Some(mut input) = service.stdin.take()
        && installing
    {
        input.write_all(b"I")?;
    }
    let deadline = Instant::now() + Duration::from_secs(if installing { 120 } else { 15 });
    while service.try_wait()?.is_none() {
        if Instant::now() >= deadline {
            service.kill()?;
            service.wait()?;
            return Err(io::Error::other("Timed out closing Crab services"));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    if installing {
        let status = service.wait()?;
        if status.code() == Some(42) {
            // The service replaced the bundle. Release the profile before
            // starting its new owner, including for a custom profile.
            drop(lock);
            #[cfg(target_os = "linux")]
            let executable = env::var_os("APPIMAGE")
                .map(PathBuf::from)
                .ok_or_else(|| io::Error::other("Missing AppImage path"))?;
            Command::new(executable)
                .args(env::args_os().skip(1))
                .spawn()?;
        } else if !status.success() {
            return Err(io::Error::other(
                "Could not install the update. Reopen Crab and try again.",
            ));
        }
    }
    #[cfg(target_os = "linux")]
    let code = ExitCode::from(code);
    Ok(code)
}

fn main() -> ExitCode {
    match launch() {
        Ok(code) => code,
        Err(error) => {
            eprintln!("Crab: {error}");
            if !env::args()
                .nth(1)
                .is_some_and(|arg| arg.starts_with("--desktop-"))
            {
                MessageDialog::new()
                    .set_title("Crab")
                    .set_description(error.to_string())
                    .show();
            }
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::drag_edges;

    #[test]
    fn title_bar_accepts_only_ordered_drag_regions() {
        assert_eq!(
            drag_edges("titlebar:120,460,524,800"),
            Some([120, 460, 524, 800])
        );
        for message in [
            "close",
            "titlebar:8,4,10,14",
            "titlebar:0,1,2",
            "titlebar:0,1,2,3,4",
            "titlebar:-1,0,1,2",
        ] {
            assert_eq!(drag_edges(message), None, "{message}");
        }
    }
}
