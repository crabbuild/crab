use nsh_core::desktop::{
    CloseReason, WindowAttributes, WindowKind, WindowLevel, WindowMode, WindowPlacement,
    WindowPosition,
};
use nsh_core::element::desktop::{
    MenuItem, WindowRef, current_window, open_window, register_global_shortcut, set_tray, tray,
    unregister_global_shortcut, window,
};
use nsh_core::element::{AdaptiveColor, ImageSrc, input};
use nsh_core::prelude::*;

const SHORTCUTS: [(&str, &str); 2] = [("mod+shift+space", "mini"), ("ctrl+alt+j", "quick")];
const VISIBLE: usize = 10;

// The WebView owns repository and command state. Only display strings and
// opaque action IDs cross into native menus, never shell commands or arguments.
type Item = [String; 3];
type Catalog = (String, Vec<Item>, [u32; 4]);

#[derive(Clone)]
pub struct Launcher {
    main: WindowRef,
    web: ElementRef,
    catalog: Signal<Catalog>,
    results: Signal<(String, Vec<Item>)>,
    background: Signal<bool>,
    shortcuts: Signal<bool>,
    previous: Signal<Option<(WindowPlacement, bool)>>,
}

impl Launcher {
    pub fn install(web: ElementRef, request_quit: impl Fn() + Copy + 'static) -> Self {
        let this = Self {
            main: current_window(),
            web,
            catalog: signal(Catalog::default()),
            results: signal(Default::default()),
            background: signal(false),
            shortcuts: signal(false),
            previous: signal(None),
        };
        let close = this.clone();
        this.main.on_close_press(move |reason| {
            if reason != CloseReason::System && close.previous.get().is_some() {
                close.send("quick-exit");
            } else if reason != CloseReason::System
                && close.background.get()
                && !close.catalog.get().0.is_empty()
            {
                close.main.hide();
            } else {
                request_quit();
            }
        });
        let owner = this.clone();
        effect(move || {
            let (summary, items, _) = owner.catalog.get();
            if summary.is_empty() {
                return;
            }
            let mut menu = vec![
                owner.action("Open Crab", "show"),
                owner.action("Crab Mini…", "mini"),
                MenuItem::separator(),
                MenuItem::new(&summary).disabled(true),
            ];
            for [id, name, detail] in items
                .iter()
                .filter(|item| item[0].starts_with("repo:"))
                .take(6)
            {
                let label = if detail.is_empty() {
                    name.clone()
                } else {
                    format!("{name}   {detail}")
                };
                menu.push(owner.action(&label, id));
            }
            menu.push(MenuItem::separator());
            for [id, name, detail] in items.iter().filter(|i| i[0].starts_with("tab:")).take(4) {
                menu.push(owner.action(&format!("{name}   {detail}"), id));
            }
            for [id, name, _] in &items {
                if matches!(id.as_str(), "quick" | "activity" | "worktree") {
                    menu.push(owner.action(name, id));
                }
            }
            menu.push(MenuItem::separator());
            menu.push(MenuItem::new("Quit Crab").on_select(request_quit));
            let icon = ImageSrc::svg_markup(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="22" height="22" viewBox="0 0 22 22"><path stroke="#eb5a36" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" fill="none" d="M5 6V3M17 6V3M5 6 2 4v4l4 3m11-5 3-2v4l-4 3M6 13H3l-1 2m5 1H5l-2 3m13-6h3l1 2m-5 1h2l2 3M6 12c0-6 10-6 10 0s-10 6-10 0Z"/></svg>"##,
            );
            set_tray(
                tray()
                    .icon(icon)
                    .tooltip(format!("Crab · {summary}"))
                    .menu(menu),
            );
        });
        this
    }

    fn action(&self, name: &str, id: &str) -> MenuItem {
        let launcher = self.clone();
        let id = id.to_owned();
        MenuItem::new(name).on_select(move || launcher.run(&id))
    }

    fn send(&self, id: &str) {
        let encoded = serde_json::Value::String(id.to_owned());
        self.web.inject_java_script(format!(
            "window.dispatchEvent(new CustomEvent('crab:launcher',{{detail:{encoded}}}))"
        ));
    }

    fn run(&self, id: &str) {
        if id == "mini" {
            let owner = self.clone();
            // The rounded panel leaves its corners unpainted. Let the desktop show through.
            let mut attrs = WindowAttributes::default();
            attrs.transparent = Some(true);
            open_window(
                window()
                    .id("mini")
                    .kind(WindowKind::Popup)
                    .attributes(attrs)
                    .title("Crab Mini")
                    .default_size(size(px(564.), px(464.)))
                    .default_position(WindowPosition::Center)
                    .content(move || panel(owner.clone())),
            );
        } else {
            if id != "quick" {
                self.main.focus();
            }
            self.send(id);
        }
    }

    // Reuse the live terminal and its single IPC owner. Restoring the previous
    // placement avoids reattaching PTYs or persisting the compact window size.
    fn compact(&self, enabled: bool, hide: bool) {
        let mut attrs = WindowAttributes::default();
        if enabled {
            if self.previous.get().is_some() {
                return;
            }
            let Some(state) = self.main.state() else {
                return;
            };
            self.previous.set(Some((state.placement, state.focused)));
            let mut bounds = state.bounds;
            let width = bounds.size.width.0.min(960.);
            bounds.origin.x.0 += (bounds.size.width.0 - width) / 2.;
            bounds.size.width = px(width);
            bounds.size.height = px(bounds.size.height.0.min(480.));
            attrs.level = Some(WindowLevel::Floating);
            self.main.set(attrs);
            self.main
                .set_placement(WindowPlacement::new(WindowMode::Normal, bounds));
            self.main.focus();
        } else if let Some((placement, focused)) = self.previous.get() {
            self.previous.set(None);
            attrs.level = Some(WindowLevel::Normal);
            self.main.set(attrs);
            self.main.set_placement(placement);
            if hide && !focused {
                self.main.hide();
            } else {
                self.main.focus();
            }
        }
    }

    pub fn message(&self, message: &str) -> bool {
        if let Some(json) = message.strip_prefix("catalog:") {
            if let Ok(items) = serde_json::from_str::<Catalog>(json) {
                self.catalog.set(items);
            }
        } else if let Some(json) = message.strip_prefix("results:") {
            if let Ok(results) = serde_json::from_str(json) {
                self.results.set(results);
            }
        } else if let Some(json) = message.strip_prefix("launcher-settings:") {
            if let Ok([background, enabled]) = serde_json::from_str::<[bool; 2]>(json) {
                self.background.set(background);
                if self.shortcuts.get() != enabled {
                    self.shortcuts.set(enabled);
                    for (key, action) in SHORTCUTS {
                        if !enabled {
                            unregister_global_shortcut(key);
                            continue;
                        }
                        let owner = self.clone();
                        let registered = register_global_shortcut(key, move || owner.run(action));
                        let notify = self.clone();
                        spawn(async move {
                            if !registered.await && notify.shortcuts.get() {
                                notify.send(&format!("unavailable:{action}"));
                            }
                        });
                    }
                }
            }
        } else {
            match message {
                "mini" => self.run("mini"),
                "compact" => self.compact(true, false),
                "restore" => self.compact(false, false),
                "dismiss" => self.compact(false, true),
                _ => return false,
            }
        }
        true
    }
}

fn matches(items: Vec<Item>, query: &str) -> Vec<Item> {
    let query = query.to_lowercase();
    items
        .into_iter()
        .filter(|[_, label, hint]| {
            let words = format!("{label} {hint}").to_lowercase();
            query.split_whitespace().all(|word| words.contains(word))
        })
        .collect()
}

fn panel(owner: Launcher) -> impl IntoElement {
    let query = signal(String::new());
    let selected = signal(0usize);
    let catalog = owner.catalog;
    let results = owner.results;
    results.set(Default::default());
    owner.send("mini-open");
    let close = owner.clone();
    cleanup(move || close.send("mini-close"));
    let search = owner.clone();
    let rows = computed(move || {
        let q = query.get();
        let mut found = matches(catalog.get().1, &q);
        let (needle, extra) = results.get();
        if needle == q {
            found.extend(extra);
        }
        found
    });
    let popup = current_window();
    let choose = move |index: usize| {
        if let Some([id, ..]) = rows.get().get(index) {
            popup.close();
            owner.run(id);
        }
    };
    for (key, forward) in [("down", true), ("up", false)] {
        let opts = KeyOptions {
            when: nsh_core::keymap::When::Always,
            repeat: true,
            ..Default::default()
        };
        on_key_with(key, opts, move |_| {
            let n = rows.get().len().max(1);
            selected.update(|i| *i = (*i + if forward { 1 } else { n - 1 }) % n);
        });
    }
    let submit = choose.clone();
    let [bg, fg, muted, accent] = catalog.get_untracked().2.map(|v| AdaptiveColor::rgb(v, v));
    let remainder = std::cell::Cell::new(0.);
    view()
        .on_wheel(move |event: &WheelEvent| {
            let delta = remainder.get() - event.delta.points(px(36.)).y.0;
            remainder.set(delta % 36.);
            let steps = (delta / 36.) as isize;
            if steps != 0 {
                let last = rows.get().len().saturating_sub(1);
                selected.update(|i| *i = i.saturating_add_signed(steps).min(last));
            }
        })
        .flex_1()
        .bg(bg)
        .p(px(12.))
        .rounded(px(14.))
        .child(
            input()
                .auto_focus(true)
                .placeholder("Search repos, files, branches, recent commits or commands…")
                .placeholder_color(muted.light)
                .text_size(px(16.))
                .text_color(fg)
                .h(px(44.))
                .px(px(10.))
                .on_change(move |s: &str| {
                    search.send(&format!("search:{s}"));
                    query.set(s.to_owned());
                    selected.set(0);
                })
                .on_submit(move |_: &str| submit(selected.get())),
        )
        .child(view().flex_1().child(dynamic(move || {
            let active = selected.get();
            let items = rows.get();
            let first = active
                .saturating_sub(VISIBLE / 2)
                .min(items.len().saturating_sub(VISIBLE));
            let mut list = view();
            if items.is_empty() {
                return list.child(text("No matches").text_color(muted).p(px(12.)));
            }
            for (index, [_, label, detail]) in
                items.into_iter().enumerate().skip(first).take(VISIBLE)
            {
                let run = choose.clone();
                list = list.child(
                    view()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .h(px(36.))
                        .px(px(10.))
                        .rounded(px(7.))
                        .cursor_pointer()
                        .bg(if index == active { accent } else { bg })
                        .on_press(move || run(index))
                        .child(text(label).truncate().text_color(fg).text_size(px(14.)))
                        .child(text(detail).truncate().text_color(muted).text_size(px(12.))),
                );
            }
            list
        })))
        .child(
            view()
                .flex_row()
                .justify_between()
                .px(px(10.))
                .child(
                    text(move || {
                        SharedString::from(format!("Crab Mini  ·  {} results", rows.get().len()))
                    })
                    .text_color(muted)
                    .text_size(px(12.)),
                )
                .child(
                    text("↑ ↓  Select     ↵  Open     Esc  Close")
                        .text_color(muted)
                        .text_size(px(12.)),
                ),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_uses_all_words_in_any_order_across_title_and_detail() {
        let item = ["repo:a".to_owned(), "Crab DB".to_owned(), "Main".to_owned()];
        assert_eq!(matches(vec![item.clone()], "MAIN crab"), vec![item.clone()]);
        assert!(matches(vec![item], "other").is_empty());
    }
}
