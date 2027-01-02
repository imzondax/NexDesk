// NexDesk, ZNDX Software
//! The small windows above a session: quick switch, and the bar in full screen.
use crate::sessions::{self, status_of};
use crate::ui::{App, Choice, FullBar, MainWindow, Part, Popup, QuickSwitch};
use crate::{STATE, apply_look, host, with_window};
use nexdesk_core::{Connection, fuzzy};
use slint::{ComponentHandle, LogicalSize, ModelRc, PhysicalPosition, Timer, VecModel};
use std::cell::RefCell;
use std::time::Duration;

/// Created when first needed, which keeps the start fast.
#[derive(Default)]
struct Overlays {
    quick: Option<QuickSwitch>,
    bar: Option<FullBar>,
}

thread_local! {
    static OVERLAYS: RefCell<Overlays> = RefCell::default();
}

pub fn quick() -> Option<QuickSwitch> {
    OVERLAYS.with_borrow(|o| o.quick.as_ref().map(ComponentHandle::clone_strong))
}

pub fn bar() -> Option<FullBar> {
    OVERLAYS.with_borrow(|o| o.bar.as_ref().map(ComponentHandle::clone_strong))
}

/// Runs `action` after the current callback, so a window is never hidden from inside itself.
fn later(action: fn(&MainWindow)) {
    let _ = slint::invoke_from_event_loop(move || with_window(action));
}

/// Centres a small window horizontally over the main window. `size` and `top` are logical.
fn centre(main: &MainWindow, small: &slint::Window, size: LogicalSize, top: f32) {
    let main = main.window();
    let (scale, corner) = (main.scale_factor(), main.position());
    let x = (main.size().width as f32 - size.width * scale) / 2.0;
    small.set_size(size);
    small.set_position(PhysicalPosition::new(
        corner.x + x as i32,
        corner.y + (top * scale) as i32,
    ));
}

/// Puts a new window above the main window as soon as its native window exists.
fn settle<T: ComponentHandle + 'static>(small: T, keyboard: bool, then: fn(&MainWindow, &T)) {
    Timer::single_shot(Duration::from_millis(1), move || {
        if !small.window().is_visible() {
            return; // Closed again already.
        }
        if host::float(small.window(), keyboard) {
            with_window(|main| then(main, &small));
        } else {
            settle(small, keyboard, then);
        }
    });
}

/// Splits a name so that the letters at `hits` can be marked.
fn parts(name: &str, hits: &[usize]) -> Vec<Part> {
    let mut parts: Vec<(String, bool)> = Vec::new();
    for (i, letter) in name.chars().enumerate() {
        let hit = hits.contains(&i);
        match parts.last_mut() {
            Some((text, same)) if *same == hit => text.push(letter),
            _ => parts.push((letter.into(), hit)),
        }
    }
    let part = |(text, hit): (String, bool)| Part {
        text: text.into(),
        hit,
    };
    parts.into_iter().map(part).collect()
}

/// Whether the group or a tag has the query in it. Not letter by letter, which would find too much.
fn in_words(query: &str, c: &Connection) -> bool {
    let query = query.trim().to_lowercase();
    let mut words = std::iter::once(&c.group).chain(&c.tags);
    words.any(|w| w.to_lowercase().contains(&query))
}

/// Open sessions in tab order, then the other connections by rank.
fn choices(query: &str) -> Vec<Choice> {
    STATE.with_borrow(|state| {
        let ids = state.sessions.ids();
        let find = |id: &i64| state.connections.iter().find(|c| c.id == Some(*id));
        let open = ids.iter().enumerate().map(|(i, id)| (Some(i), find(id)));
        let closed = state
            .connections
            .iter()
            .filter(|c| c.id.is_some_and(|id| !ids.contains(&id)));
        let mut last_section = None;
        let mut end = 8.0;
        let choice = |(tab, connection): (Option<usize>, Option<&Connection>)| {
            let connection = connection?;
            let hits = fuzzy(query, &connection.name)
                .or_else(|| fuzzy(query, &connection.host).map(|_| Vec::new()))
                .or_else(|| in_words(query, connection).then(Vec::new))?;
            let id = connection.id? as i32;
            let first = last_section.replace(tab.is_some()) != Some(tab.is_some());
            // The first one has the heading of its section above it.
            let y = end + if first { 32.0 } else { 0.0 };
            end = y + 44.0;
            Some(Choice {
                y,
                id,
                first_session: first && tab.is_some(),
                first_saved: first && tab.is_none(),
                name: ModelRc::new(VecModel::from(parts(&connection.name, &hits))),
                plain_name: connection.name.as_str().into(),
                host: crate::address(connection).into(),
                keys: match tab {
                    Some(i @ 0..=8) => slint::format!("Ctrl+{}", i + 1),
                    _ => Default::default(),
                },
                status: status_of(&state.sessions, connection.id),
            })
        };
        open.chain(closed.map(|c| (None, Some(c))))
            .filter_map(choice)
            .collect()
    })
}

fn fill(quick: &QuickSwitch) {
    let choices = choices(&quick.get_query());
    quick.set_selected(0);
    quick.set_choices(ModelRc::new(VecModel::from(choices)));
}

fn place_quick(main: &MainWindow) {
    if let Some(quick) = quick() {
        let size = LogicalSize::new(620.0, quick.get_wanted_height());
        centre(main, quick.window(), size, 96.0);
    }
}

pub fn toggle_quick_switch(main: &MainWindow) {
    if quick().is_some_and(|q| q.window().is_visible()) {
        hide_quick_switch(main);
        return;
    }
    if main.global::<App>().get_popup() != Popup::None {
        return;
    }
    let quick = match quick() {
        Some(quick) => quick,
        None => {
            // Without this window NexDesk still works through its tabs.
            let Ok(quick) = QuickSwitch::new() else {
                return;
            };
            let weak = quick.as_weak();
            quick.on_edited(move || {
                if let Some(quick) = weak.upgrade() {
                    fill(&quick);
                }
            });
            quick.on_resized(|| later(place_quick));
            quick.on_dismiss(|| later(hide_quick_switch));
            quick.on_left(|| later(close_if_left));
            quick.on_pick(|id| {
                let _ = slint::invoke_from_event_loop(move || {
                    with_window(|main| {
                        hide_quick_switch(main);
                        sessions::open(main, id.into());
                    });
                });
            });
            OVERLAYS.with_borrow_mut(|o| o.quick = Some(quick.clone_strong()));
            quick
        }
    };
    apply_look(main);
    quick.set_settled(false);
    quick.set_query("".into());
    fill(&quick);
    place_quick(main);
    if quick.show().is_ok() {
        settle(quick, true, |main, quick| {
            quick.invoke_take_keyboard();
            quick.set_settled(true);
            place_quick(main);
        });
    }
}

fn close_if_left(main: &MainWindow) {
    if quick().is_some_and(|q| !host::is_active(q.window())) {
        hide_quick_switch(main);
    }
}

pub fn hide_quick_switch(_: &MainWindow) {
    if let Some(quick) = quick().filter(|q| q.window().is_visible()) {
        // First, so that Windows does not activate another app when the list disappears.
        host::activate();
        let _ = quick.hide();
    }
}

fn place_bar(main: &MainWindow) {
    if let Some(bar) = bar() {
        let size = LogicalSize::new(bar.get_wanted_width(), 44.0);
        centre(main, bar.window(), size, 12.0);
    }
}

pub fn show_bar(main: &MainWindow) {
    if bar().is_none() {
        let Ok(bar) = FullBar::new() else { return };
        bar.on_resized(|| later(place_bar));
        bar.on_previous(|| later(|main| sessions::step(main, -1)));
        bar.on_next(|| later(|main| sessions::step(main, 1)));
        bar.on_open_palette(|| later(toggle_quick_switch));
        bar.on_exit(|| later(sessions::toggle_full));
        OVERLAYS.with_borrow_mut(|o| o.bar = Some(bar));
    }
    let Some(bar) = bar() else { return };
    apply_look(main);
    let current = main.global::<App>().get_current();
    bar.set_name(current.name);
    bar.set_status(current.status);
    bar.set_environment(current.environment);
    if !bar.window().is_visible() && bar.show().is_ok() {
        settle(bar, false, |main, _| place_bar(main));
    }
}

pub fn hide_bar() {
    if let Some(bar) = bar() {
        let _ = bar.hide();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_the_matching_letters() {
        let marked: Vec<_> = parts("FS01 sørver", &[1, 5, 6])
            .into_iter()
            .map(|p| (p.text.to_string(), p.hit))
            .collect();
        let expected = [
            ("F", false),
            ("S", true),
            ("01 ", false),
            ("sø", true),
            ("rver", false),
        ];
        assert_eq!(marked, expected.map(|(t, h)| (t.to_owned(), h)));
    }
}
