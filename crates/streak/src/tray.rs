//! System tray icon and menu. Must be created and polled on the thread that runs the message loop.

use anyhow::{Context, Result};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TrayState {
    Buffering,
    Saving,
    Idle,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    OpenUi,
    Save,
    TogglePause,
    OpenClips,
    OpenConfig,
    OpenLogs,
    OpenLastClip,
    ToggleAutostart,
    Quit,
}

pub struct Tray {
    icon: TrayIcon,
    icons: [Icon; 3],
    state: TrayState,
    status: MenuItem,
    pause: MenuItem,
    save: MenuItem,
    autostart: CheckMenuItem,
    ids: Vec<(MenuId, Action)>,
    tooltip: String,
}

fn make_icon(rgba: &[u8]) -> Result<Icon> {
    Icon::from_rgba(rgba.to_vec(), 32, 32).context("tray icon")
}

impl Tray {
    pub fn new(hotkey_label: &str, autostart: bool, tooltip: &str) -> Result<Tray> {
        let icons = [
            make_icon(include_bytes!(concat!(
                env!("OUT_DIR"),
                "/tray_buffering.rgba"
            )))?,
            make_icon(include_bytes!(concat!(
                env!("OUT_DIR"),
                "/tray_saving.rgba"
            )))?,
            make_icon(include_bytes!(concat!(env!("OUT_DIR"), "/tray_idle.rgba")))?,
        ];
        let status = MenuItem::new("Starting...", false, None);
        let open_ui = MenuItem::new("Open Streak", true, None);
        let save = MenuItem::new(format!("Save clip ({hotkey_label})"), true, None);
        let pause = MenuItem::new("Pause buffer", true, None);
        let clips = MenuItem::new("Open clips folder", true, None);
        let config = MenuItem::new("Open config file", true, None);
        let logs = MenuItem::new("Open logs folder", true, None);
        let last = MenuItem::new("Open last clip", true, None);
        let auto = CheckMenuItem::new("Start with Windows", true, autostart, None);
        let quit = MenuItem::new("Quit", true, None);
        let menu = Menu::new();
        menu.append_items(&[
            &open_ui,
            &status,
            &PredefinedMenuItem::separator(),
            &save,
            &last,
            &pause,
            &clips,
            &config,
            &logs,
            &PredefinedMenuItem::separator(),
            &auto,
            &quit,
        ])
        .context("building tray menu")?;
        let ids = vec![
            (open_ui.id().clone(), Action::OpenUi),
            (save.id().clone(), Action::Save),
            (pause.id().clone(), Action::TogglePause),
            (clips.id().clone(), Action::OpenClips),
            (config.id().clone(), Action::OpenConfig),
            (logs.id().clone(), Action::OpenLogs),
            (last.id().clone(), Action::OpenLastClip),
            (auto.id().clone(), Action::ToggleAutostart),
            (quit.id().clone(), Action::Quit),
        ];
        let icon = TrayIconBuilder::new()
            .with_icon(icons[0].clone())
            .with_tooltip(tooltip)
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .build()
            .context("creating tray icon (Shell_NotifyIcon)")?;
        tracing::info!("tray icon created");
        Ok(Tray {
            icon,
            icons,
            state: TrayState::Buffering,
            status,
            pause,
            save,
            autostart: auto,
            ids,
            tooltip: tooltip.to_string(),
        })
    }

    pub fn set_state(&mut self, state: TrayState) {
        if self.state == state {
            return;
        }
        self.state = state;
        let i = match state {
            TrayState::Buffering => 0,
            TrayState::Saving => 1,
            TrayState::Idle => 2,
        };
        if let Err(e) = self.icon.set_icon(Some(self.icons[i].clone())) {
            tracing::warn!("set tray icon: {e}");
        }
    }

    pub fn set_status(&self, text: &str) {
        self.status.set_text(text);
    }

    pub fn set_tooltip(&mut self, text: &str) {
        if self.tooltip != text {
            self.tooltip = text.to_string();
            let _ = self.icon.set_tooltip(Some(text));
        }
    }

    pub fn set_paused(&self, paused: bool) {
        self.pause.set_text(if paused {
            "Resume buffer"
        } else {
            "Pause buffer"
        });
    }

    pub fn set_save_label(&self, hotkey_label: &str) {
        self.save.set_text(format!("Save clip ({hotkey_label})"));
    }

    pub fn set_autostart_checked(&self, on: bool) {
        self.autostart.set_checked(on);
    }

    /// Menu actions triggered since the last call.
    pub fn poll(&self) -> Vec<Action> {
        let mut out = Vec::new();
        while let Ok(ev) = MenuEvent::receiver().try_recv() {
            if let Some((_, a)) = self.ids.iter().find(|(id, _)| *id == ev.id) {
                out.push(*a);
            }
        }
        while let Ok(ev) = TrayIconEvent::receiver().try_recv() {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = ev
            {
                out.push(Action::OpenUi);
            }
        }
        out
    }
}
