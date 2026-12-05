//! A vertical bar with one button per left or right dock panel, like the activity
//! bar in VS Code. Adapted from Wu (https://github.com/dstrml/wu), GPL-3.0-or-later.

use crate::dock::{Dock, DockPosition, PanelHandle};
use crate::pane::DeploySearch;
use crate::{ActivityBarSettings, Workspace};
use db::kvp::KeyValueStore;
use gpui::{
    Action, Anchor, AnyElement, App, Context, Entity, FocusHandle, IntoElement, ParentElement,
    Pixels, Render, SharedString, Styled, Subscription, Task, WeakEntity, Window, px, rems,
};
use settings::{ActivityBarPosition, Settings as _, SettingsStore};
use std::sync::Arc;
use ui::{
    ButtonSize, ContextMenu, CountBadge, Icon, IconButton, IconName, IconPosition, IconSize,
    PopoverMenu, Tooltip, prelude::*, right_click_menu,
};
use util::ResultExt as _;

const ICON_SIZE: Rems = rems(1.25);

/// Panels are listed in this order by `Panel::panel_key()` until the user drags
/// them around. Panels not listed come after, in dock order (left dock first).
const DEFAULT_ORDER: [&str; 7] = [
    "ProjectPanel",
    SEARCH_KEY,
    "GitPanel",
    "OutlinePanel",
    "DebugPanel",
    "agent_panel",
    "CollaborationPanel",
];

/// Zed has no search panel: this entry opens project search in the editor area.
const SEARCH_KEY: &str = "ProjectSearch";

const ORDER_KEY: &str = "activity_bar_order";

fn on_right(cx: &App) -> bool {
    ActivityBarSettings::get_global(cx).position == ActivityBarPosition::Right
}

/// Where a menu opens: away from the window edge the bar is on.
fn menu_anchors(top: bool, cx: &App) -> (Anchor, Anchor) {
    match (top, on_right(cx)) {
        (true, false) => (Anchor::TopLeft, Anchor::TopRight),
        (true, true) => (Anchor::TopRight, Anchor::TopLeft),
        (false, false) => (Anchor::BottomLeft, Anchor::BottomRight),
        (false, true) => (Anchor::BottomRight, Anchor::BottomLeft),
    }
}

pub(crate) fn bar_width(window: &Window) -> Pixels {
    ICON_SIZE.to_pixels(window.rem_size()) + px(24.)
}

fn dock_label(position: DockPosition) -> &'static str {
    match position {
        DockPosition::Left => "Left",
        DockPosition::Right => "Right",
        DockPosition::Bottom => "Bottom",
    }
}

pub struct ActivityBar {
    workspace: WeakEntity<Workspace>,
    left_dock: Entity<Dock>,
    right_dock: Entity<Dock>,
    order: Vec<String>,
    _serialization: Task<()>,
    _subscriptions: Vec<Subscription>,
}

#[derive(Clone)]
pub struct DraggedActivityBarEntry {
    key: &'static str,
    icon: IconName,
}

impl Render for DraggedActivityBarEntry {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .p_1()
            .rounded_md()
            .bg(cx.theme().colors().elevated_surface_background)
            .child(Icon::new(self.icon).size(IconSize::Custom(ICON_SIZE)))
    }
}

enum ActivityBarEntry {
    Panel {
        dock: Entity<Dock>,
        panel_index: usize,
        panel: Arc<dyn PanelHandle>,
        icon: IconName,
        icon_tooltip: &'static str,
    },
    Search,
}

impl ActivityBarEntry {
    fn key(&self) -> &'static str {
        match self {
            ActivityBarEntry::Panel { panel, .. } => panel.panel_key(),
            ActivityBarEntry::Search => SEARCH_KEY,
        }
    }

    fn icon(&self) -> IconName {
        match self {
            ActivityBarEntry::Panel { icon, .. } => *icon,
            ActivityBarEntry::Search => IconName::MagnifyingGlass,
        }
    }

    /// The action the button dispatches, its tooltip, whether it is shown as
    /// active, and what to focus before dispatching. The active panel's button
    /// closes its dock instead of toggling the panel.
    fn button_state(
        &self,
        window: &Window,
        cx: &App,
    ) -> (Box<dyn Action>, SharedString, bool, Option<FocusHandle>) {
        match self {
            ActivityBarEntry::Panel {
                dock,
                panel_index,
                panel,
                icon_tooltip,
                ..
            } => {
                let dock = dock.read(cx);
                let focus_handle = Some(dock.panel_button_focus_handle(window, cx));
                if dock.is_open() && dock.active_panel_index() == Some(*panel_index) {
                    let tooltip = format!("Close {} Dock", dock_label(dock.position()));
                    (dock.toggle_action(), tooltip.into(), true, focus_handle)
                } else {
                    let action = panel.toggle_action(window, cx);
                    (action, (*icon_tooltip).into(), false, focus_handle)
                }
            }
            ActivityBarEntry::Search => (
                DeploySearch::default().boxed_clone(),
                "Search Project".into(),
                false,
                None,
            ),
        }
    }
}

/// Focuses the dock first, so the panel receives focus when the dock opens.
fn activate(
    focus_handle: Option<&FocusHandle>,
    action: &dyn Action,
    window: &mut Window,
    cx: &mut App,
) {
    if let Some(focus_handle) = focus_handle {
        window.focus(focus_handle, cx);
    }
    window.dispatch_action(action.boxed_clone(), cx);
}

/// The same right-click menu as the panel buttons of the status bar: dock
/// position, flexible / fixed width, and hiding the button.
fn panel_context_menu(
    panel: Arc<dyn PanelHandle>,
    dock: Entity<Dock>,
    workspace: WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<ContextMenu> {
    let dock_position = dock.read(cx).position();
    let supports_flexible = panel.supports_flexible_size(cx);
    let currently_flexible = panel.has_flexible_size(window, cx);
    let panel_hide = panel.hide_button_setting(cx);

    ContextMenu::build(window, cx, move |mut menu, _, cx| {
        let mut has_position_entries = false;
        for position in [
            DockPosition::Left,
            DockPosition::Right,
            DockPosition::Bottom,
        ] {
            if panel.position_is_valid(position, cx) {
                let is_current = position == dock_position;
                let panel = panel.clone();
                menu = menu.toggleable_entry(
                    format!("Dock {}", dock_label(position)),
                    is_current,
                    IconPosition::Start,
                    None,
                    move |window, cx| {
                        if !is_current {
                            panel.set_position(position, window, cx);
                        }
                    },
                );
                has_position_entries = true;
            }
        }
        if supports_flexible {
            if has_position_entries {
                menu = menu.separator();
            }
            for (label, flexible) in [("Flex Width", true), ("Fixed Width", false)] {
                let panel = panel.clone();
                let dock = dock.clone();
                let workspace = workspace.clone();
                menu = menu.toggleable_entry(
                    label,
                    currently_flexible == flexible,
                    IconPosition::Start,
                    None,
                    move |window, cx| {
                        if currently_flexible != flexible
                            && let Some(workspace) = workspace.upgrade()
                        {
                            workspace.update(cx, |workspace, cx| {
                                workspace.toggle_dock_panel_flexible_size(
                                    &dock,
                                    panel.as_ref(),
                                    window,
                                    cx,
                                );
                            });
                        }
                    },
                );
            }
        }
        if let Some(hide) = panel_hide {
            menu = crate::status_bar::add_hide_button_entry(menu.separator(), hide);
        }
        menu
    })
}

impl ActivityBar {
    pub fn new(
        workspace: WeakEntity<Workspace>,
        left_dock: Entity<Dock>,
        right_dock: Entity<Dock>,
        cx: &mut Context<Self>,
    ) -> Self {
        let subscriptions = vec![
            cx.observe(&left_dock, |_, _, cx| cx.notify()),
            cx.observe(&right_dock, |_, _, cx| cx.notify()),
            cx.observe_global::<SettingsStore>(|_, cx| cx.notify()),
        ];
        let kvp = KeyValueStore::global(cx);
        cx.spawn(async move |this, cx| {
            let stored_order = cx
                .background_spawn(async move { kvp.read_kvp(ORDER_KEY) })
                .await
                .log_err()
                .flatten()
                .and_then(|json| serde_json::from_str::<Vec<String>>(&json).log_err());
            if let Some(order) = stored_order {
                this.update(cx, |this, cx| {
                    this.order = order;
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
        Self {
            workspace,
            left_dock,
            right_dock,
            order: DEFAULT_ORDER.iter().map(|key| key.to_string()).collect(),
            _serialization: Task::ready(()),
            _subscriptions: subscriptions,
        }
    }

    fn entries(&self, window: &Window, cx: &App) -> Vec<ActivityBarEntry> {
        let mut entries = vec![ActivityBarEntry::Search];
        for dock in [&self.left_dock, &self.right_dock] {
            for (panel_index, panel) in dock.read(cx).panels().enumerate() {
                let Some(icon) = panel.icon(window, cx) else {
                    continue;
                };
                let Some(icon_tooltip) = panel.icon_tooltip(window, cx) else {
                    continue;
                };
                entries.push(ActivityBarEntry::Panel {
                    dock: dock.clone(),
                    panel_index,
                    panel: panel.clone(),
                    icon,
                    icon_tooltip,
                });
            }
        }
        // Stable sort: entries missing from the order keep their dock order.
        entries.sort_by_key(|entry| {
            self.order
                .iter()
                .position(|key| key == entry.key())
                .unwrap_or(self.order.len())
        });
        entries
    }

    pub fn entry_keys(&self, window: &Window, cx: &App) -> Vec<&'static str> {
        self.entries(window, cx)
            .iter()
            .map(ActivityBarEntry::key)
            .collect()
    }

    /// Moves the dragged entry into the slot of the entry it was dropped on, and
    /// remembers the order across restarts.
    pub fn move_entry(
        &mut self,
        dragged_key: &str,
        target_key: &str,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if dragged_key == target_key {
            return;
        }
        let mut keys: Vec<String> = self
            .entry_keys(window, cx)
            .into_iter()
            .map(str::to_string)
            .collect();
        let (Some(from), Some(to)) = (
            keys.iter().position(|key| key == dragged_key),
            keys.iter().position(|key| key == target_key),
        ) else {
            return;
        };
        let dragged = keys.remove(from);
        keys.insert(to, dragged);
        self.order = keys;
        let json = serde_json::to_string(&self.order).log_err();
        let kvp = KeyValueStore::global(cx);
        self._serialization = cx.background_spawn(async move {
            if let Some(json) = json {
                kvp.write_kvp(ORDER_KEY.to_string(), json).await.log_err();
            }
        });
        cx.notify();
    }

    /// Does what clicking the entry's button does. Returns false when there is
    /// no entry with the given key.
    pub fn activate_entry(&self, key: &str, window: &mut Window, cx: &mut App) -> bool {
        let entries = self.entries(window, cx);
        let Some(entry) = entries.iter().find(|entry| entry.key() == key) else {
            return false;
        };
        let (action, _, _, focus_handle) = entry.button_state(window, cx);
        activate(focus_handle.as_ref(), &*action, window, cx);
        true
    }

    fn render_entry(
        &self,
        entry: ActivityBarEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = entry.key();
        let icon = entry.icon();
        let (action, tooltip, is_active, focus_handle) = entry.button_state(window, cx);
        let badge_count = match &entry {
            ActivityBarEntry::Panel { panel, .. } => panel
                .icon_label(window, cx)
                .and_then(|label| label.parse::<usize>().ok()),
            ActivityBarEntry::Search => None,
        };

        let button = move |is_menu_open: bool| {
            // Include the active state in the element id so the cached tooltip is
            // rebuilt when the panel is toggled from the keyboard.
            IconButton::new((key, is_active as u64), icon)
                .size(ButtonSize::Large)
                .icon_size(IconSize::Custom(ICON_SIZE))
                .toggle_state(is_active)
                .tab_index(0isize)
                .aria_label(tooltip.clone())
                .on_click({
                    let action = action.boxed_clone();
                    move |_, window, cx| activate(focus_handle.as_ref(), &*action, window, cx)
                })
                .when(!is_menu_open, |this| {
                    this.tooltip(move |_window, cx| {
                        Tooltip::for_action(tooltip.clone(), &*action, cx)
                    })
                })
        };

        let position = self
            .order
            .iter()
            .position(|ordered| ordered == key)
            .unwrap_or(self.order.len());
        let order = self.order.clone();
        let drop_indicator_above = move |dragged: &DraggedActivityBarEntry| {
            order
                .iter()
                .position(|ordered| ordered == dragged.key)
                .is_none_or(|dragged_position| position < dragged_position)
        };
        let on_drop = cx.listener(move |this, dragged: &DraggedActivityBarEntry, window, cx| {
            this.move_entry(dragged.key, key, window, cx);
        });
        let draggable = move |is_menu_open: bool| {
            div()
                .id(SharedString::from(format!("activity-bar-entry-{key}")))
                .relative()
                .rounded_md()
                .on_drag(DraggedActivityBarEntry { key, icon }, |entry, _, _, cx| {
                    cx.new(|_| entry.clone())
                })
                .drag_over::<DraggedActivityBarEntry>(move |style, dragged, _, cx| {
                    let colors = cx.theme().colors();
                    let style = style
                        .bg(colors.drop_target_background)
                        .border_color(colors.drop_target_border);
                    if drop_indicator_above(dragged) {
                        style.border_t_2()
                    } else {
                        style.border_b_2()
                    }
                })
                .on_drop(on_drop)
                .child(button(is_menu_open))
                .when_some(badge_count, |this, count| {
                    this.child(CountBadge::new(count))
                })
        };

        match entry {
            ActivityBarEntry::Panel { dock, panel, .. } => {
                let workspace = self.workspace.clone();
                let (menu_anchor, menu_attach) = menu_anchors(true, cx);
                right_click_menu(SharedString::from(format!("activity-bar-{key}")))
                    .menu(move |window, cx| {
                        panel_context_menu(
                            panel.clone(),
                            dock.clone(),
                            workspace.clone(),
                            window,
                            cx,
                        )
                    })
                    .anchor(menu_anchor)
                    .attach(menu_attach)
                    .trigger(move |is_menu_open, _window, _cx| draggable(is_menu_open))
                    .into_any_element()
            }
            ActivityBarEntry::Search => draggable(false).into_any_element(),
        }
    }

    fn render_manage_menu(&self, cx: &App) -> impl IntoElement {
        let (anchor, attach) = menu_anchors(false, cx);
        PopoverMenu::new("activity-bar-manage-menu")
            .trigger_with_tooltip(
                IconButton::new("activity-bar-manage", IconName::Settings)
                    .size(ButtonSize::Large)
                    .icon_size(IconSize::Custom(ICON_SIZE))
                    .tab_index(0isize)
                    .aria_label("Manage"),
                Tooltip::text("Manage"),
            )
            .menu(|window, cx| {
                Some(ContextMenu::build(window, cx, |menu, _, _| {
                    menu.action("Settings", Box::new(zed_actions::OpenSettings))
                        .action("Keymap", Box::new(zed_actions::OpenKeymap))
                        .action(
                            "Themes…",
                            zed_actions::theme_selector::Toggle::default().boxed_clone(),
                        )
                        .action(
                            "Icon Themes…",
                            zed_actions::icon_theme_selector::Toggle::default().boxed_clone(),
                        )
                        .action(
                            "Extensions",
                            zed_actions::Extensions::default().boxed_clone(),
                        )
                }))
            })
            .anchor(anchor)
            .attach(attach)
    }
}

impl Render for ActivityBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entries = self.entries(window, cx);
        let buttons: Vec<AnyElement> = entries
            .into_iter()
            .map(|entry| self.render_entry(entry, window, cx))
            .collect();
        let colors = cx.theme().colors();
        v_flex()
            .id("activity-bar")
            .flex_none()
            .w(bar_width(window))
            .h_full()
            .items_center()
            .gap_2()
            .py_1()
            .bg(colors.status_bar_background)
            .map(|bar| {
                if on_right(cx) {
                    bar.border_l_1()
                } else {
                    bar.border_r_1()
                }
            })
            .border_color(colors.border)
            .children(buttons)
            .child(div().flex_1())
            .child(self.render_manage_menu(cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MultiWorkspace;
    use crate::dock::{Panel, PanelEvent};
    use crate::tests::init_test;
    use gpui::{EventEmitter, Focusable, TestAppContext, actions, div};
    use project::{FakeFs, Project};

    actions!(activity_bar_test, [ToggleFirstPanel, ToggleSecondPanel]);

    const KEYS: [&str; 2] = ["OutlinePanel", "ProjectPanel"];

    struct IconPanel<const INDEX: usize> {
        focus_handle: FocusHandle,
    }

    impl<const INDEX: usize> EventEmitter<PanelEvent> for IconPanel<INDEX> {}

    impl<const INDEX: usize> Focusable for IconPanel<INDEX> {
        fn focus_handle(&self, _cx: &App) -> FocusHandle {
            self.focus_handle.clone()
        }
    }

    impl<const INDEX: usize> Render for IconPanel<INDEX> {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div().track_focus(&self.focus_handle(cx))
        }
    }

    impl<const INDEX: usize> Panel for IconPanel<INDEX> {
        fn persistent_name() -> &'static str {
            KEYS[INDEX]
        }

        fn panel_key() -> &'static str {
            KEYS[INDEX]
        }

        fn position(&self, _: &Window, _: &App) -> DockPosition {
            DockPosition::Left
        }

        fn position_is_valid(&self, position: DockPosition) -> bool {
            position == DockPosition::Left
        }

        fn set_position(&mut self, _: DockPosition, _: &mut Window, _: &mut Context<Self>) {}

        fn default_size(&self, _: &Window, _: &App) -> Pixels {
            px(300.)
        }

        fn icon(&self, _: &Window, _: &App) -> Option<IconName> {
            Some(IconName::FileTree)
        }

        fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
            Some(KEYS[INDEX])
        }

        fn toggle_action(&self) -> Box<dyn Action> {
            if INDEX == 0 {
                ToggleFirstPanel.boxed_clone()
            } else {
                ToggleSecondPanel.boxed_clone()
            }
        }

        fn activation_priority(&self) -> u32 {
            INDEX as u32
        }
    }

    #[gpui::test]
    async fn test_activity_bar_entries_toggle_and_order(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        let project = Project::test(fs, [], cx).await;
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let workspace =
            multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());

        workspace.update_in(cx, |workspace, window, cx| {
            workspace.register_action(|workspace, _: &ToggleFirstPanel, window, cx| {
                workspace.toggle_panel_focus::<IconPanel<0>>(window, cx);
            });
            workspace.register_action(|workspace, _: &ToggleSecondPanel, window, cx| {
                workspace.toggle_panel_focus::<IconPanel<1>>(window, cx);
            });
            let outline_panel = cx.new(|cx| IconPanel::<0> {
                focus_handle: cx.focus_handle(),
            });
            let project_panel = cx.new(|cx| IconPanel::<1> {
                focus_handle: cx.focus_handle(),
            });
            workspace.add_panel(outline_panel, window, cx);
            workspace.add_panel(project_panel, window, cx);
        });
        cx.run_until_parked();

        let keys = |cx: &mut gpui::VisualTestContext| {
            workspace.update_in(cx, |workspace, window, cx| {
                workspace.activity_bar().read(cx).entry_keys(window, cx)
            })
        };
        let activate = |key: &'static str, cx: &mut gpui::VisualTestContext| {
            workspace.update_in(cx, |workspace, window, cx| {
                let activity_bar = workspace.activity_bar().clone();
                activity_bar.update(cx, |activity_bar, cx| {
                    assert!(activity_bar.activate_entry(key, window, cx));
                });
            });
            cx.run_until_parked();
        };
        let left_dock_state = |cx: &mut gpui::VisualTestContext| {
            workspace.read_with(cx, |workspace, cx| {
                let dock = workspace.left_dock().read(cx);
                (dock.is_open(), dock.active_panel_index())
            })
        };

        assert_eq!(
            keys(cx),
            vec!["ProjectPanel", SEARCH_KEY, "OutlinePanel"],
            "entries follow the default order"
        );
        assert!(!left_dock_state(cx).0);

        activate("OutlinePanel", cx);
        assert_eq!(left_dock_state(cx), (true, Some(0)), "opens the dock");

        activate("ProjectPanel", cx);
        assert_eq!(left_dock_state(cx), (true, Some(1)), "switches panels");

        activate("ProjectPanel", cx);
        assert!(!left_dock_state(cx).0, "the active entry closes the dock");

        workspace.update_in(cx, |workspace, window, cx| {
            let activity_bar = workspace.activity_bar().clone();
            activity_bar.update(cx, |activity_bar, cx| {
                activity_bar.move_entry("OutlinePanel", "ProjectPanel", window, cx);
            });
        });
        cx.run_until_parked();
        assert_eq!(
            keys(cx),
            vec!["OutlinePanel", "ProjectPanel", SEARCH_KEY],
            "a dropped entry takes the slot of the entry it was dropped on"
        );
        let stored = cx.update(|_, cx| KeyValueStore::global(cx).read_kvp(ORDER_KEY).unwrap());
        assert_eq!(
            stored.as_deref(),
            Some(r#"["OutlinePanel","ProjectPanel","ProjectSearch"]"#)
        );
    }
}
