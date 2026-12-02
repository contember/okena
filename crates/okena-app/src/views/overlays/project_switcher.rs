//! Project switcher overlay for quick project navigation.
//!
//! Provides keyboard-driven project switching with:
//! - Enter: Focus the selected project
//! - Space: Toggle project overview visibility
//! - Type to filter projects (fuzzy over name and path)

use crate::keybindings::{Cancel, JumpToProjectTerminal};
use crate::theme::{theme, with_alpha};
use crate::ui::tokens::{ui_text, ui_text_ms};
use crate::views::components::list_overlay::FilterResult;
use crate::views::components::{
    ListOverlayAction, ListOverlayConfig, ListOverlayState, badge, handle_list_overlay_key,
    keyboard_hints_footer, modal_backdrop, modal_content, modal_header,
};
use crate::views::project_hover::set_hovered_project;
use crate::workspace::state::{ProjectData, WindowId, Workspace};
use gpui::prelude::*;
use gpui::*;
use gpui_component::h_flex;
use nucleo_matcher::pattern::{AtomKind, CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32String};
use okena_ui::empty_state::empty_state;
use okena_ui::selectable_list::selectable_list_item;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Events emitted by the ProjectSwitcher overlay.
#[derive(Clone)]
pub enum ProjectSwitcherEvent {
    /// Close the overlay
    Close,
    /// Focus a specific project (makes it the only visible one)
    FocusProject(String),
    /// Toggle visibility of a project
    ToggleVisibility(String),
    /// Jump into an already-open project: focus its first terminal without
    /// changing the layout, switching to another window if that's where it's
    /// open. Only emitted for projects open somewhere.
    JumpToProject(String),
}

impl EventEmitter<ProjectSwitcherEvent> for ProjectSwitcher {}

/// Per-project visibility across all windows, projected for a switcher row.
#[derive(Clone, Copy, Default, PartialEq)]
struct ProjectOpenState {
    /// Visible (not hidden) in the window the switcher was opened from.
    open_here: bool,
    /// Number of *other* windows where the project is visible.
    open_elsewhere: usize,
}

/// Project switcher overlay for quick project navigation.
pub struct ProjectSwitcher {
    focus_handle: FocusHandle,
    state: ListOverlayState<ProjectData>,
    /// Window the switcher was opened from — visibility is per-window, so this
    /// is the "here" every row's open state is computed against.
    window_id: WindowId,
    /// Per-project open state across every window. Drives the row's open/closed
    /// treatment and the multi-window marker, and is recomputed on every
    /// workspace change so a Space toggle shows up immediately.
    open_states: HashMap<String, ProjectOpenState>,
    /// Kept so rows can read the daemon-mirrored git status (branch label).
    workspace: Entity<Workspace>,
    /// Search haystacks per project (parallel to `state.items`), prepared once:
    /// the list doesn't change while the switcher is open.
    search_keys: Vec<ProjectSearchKey>,
    /// Reused across keystrokes; nucleo's matcher carries a large scratch buffer.
    matcher: Matcher,
}

impl ProjectSwitcher {
    pub fn new(window_id: WindowId, workspace: Entity<Workspace>, cx: &mut Context<Self>) -> Self {
        // Get all projects from workspace, sorted by recency, with effective colors resolved
        let ws = workspace.read(cx);
        let projects: Vec<ProjectData> = ws
            .projects_by_recency()
            .into_iter()
            .cloned()
            .map(|mut p| {
                p.folder_color = ws.effective_folder_color(&p);
                p
            })
            .collect();
        let open_states = open_states_for(window_id, ws, &projects);
        let shared = shared_dir(&projects, dirs::home_dir().as_deref());
        let search_keys = projects
            .iter()
            .map(|project| {
                let parent_name = project
                    .worktree_info
                    .as_ref()
                    .and_then(|info| ws.project(&info.parent_project_id))
                    .map(|parent| parent.name.clone());
                ProjectSearchKey::new(project, parent_name, shared.as_deref())
            })
            .collect();

        let config = ListOverlayConfig::new("Switch Project")
            .subtitle("Type to search, Enter to focus, Space to toggle visibility")
            .searchable("Type to filter projects...")
            .size(500.0, 500.0)
            .empty_message("No projects found")
            .keyboard_hints(vec![
                ("Enter", "focus"),
                ("Space", "toggle visibility"),
                ("Esc", "close"),
            ])
            .key_context("ProjectSwitcher");

        let state = ListOverlayState::new(projects, config, cx);
        let focus_handle = state.focus_handle.clone();

        state.on_search_changed(cx, |this: &mut Self, cx| this.filter_projects(cx));

        // Space toggles visibility through the workspace: the row emits an
        // event that only lands after this frame, so rows have to follow the
        // workspace rather than the snapshot above — otherwise the toggle
        // changes the state without changing anything the user can see.

        cx.observe(&workspace, |this, workspace, cx| {
            this.open_states =
                open_states_for(this.window_id, workspace.read(cx), &this.state.items);
            cx.notify();
        })
        .detach();

        Self {
            focus_handle,
            state,
            window_id,
            open_states,
            workspace,
            search_keys,
            matcher: new_matcher(),
        }
    }

    fn close(&self, cx: &mut Context<Self>) {
        cx.emit(ProjectSwitcherEvent::Close);
    }

    fn focus_selected(&self, cx: &mut Context<Self>) {
        if let Some(project) = self.state.selected_item() {
            cx.emit(ProjectSwitcherEvent::FocusProject(project.id.clone()));
        }
    }

    fn toggle_visibility_selected(&self, cx: &mut Context<Self>) {
        if let Some(project) = self.state.selected_item() {
            cx.emit(ProjectSwitcherEvent::ToggleVisibility(project.id.clone()));
        }
    }

    /// Jump into the selected project's first terminal (Tab). No-op unless the
    /// project is open in some window — Tab is a "go to" for open projects, not
    /// an "open"; closed projects keep the modal open so the choice is obvious.
    fn jump_into_selected(&self, cx: &mut Context<Self>) {
        if let Some(project) = self.state.selected_item() {
            let open = self
                .open_states
                .get(&project.id)
                .copied()
                .unwrap_or_default();
            if open.open_here || open.open_elsewhere > 0 {
                cx.emit(ProjectSwitcherEvent::JumpToProject(project.id.clone()));
            }
        }
    }

    fn filter_projects(&mut self, cx: &Context<Self>) {
        let query = self.state.search_query(cx);
        let filtered = ranked_project_filter(&self.search_keys, &query, &mut self.matcher);
        self.state.set_filtered(filtered);
    }

    fn render_project_row(
        &self,
        display_index: usize,
        project_index: usize,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let t = theme(cx);
        let project = &self.state.items[project_index];
        let is_selected = display_index == self.state.selected_index;
        let project_id = project.id.clone();
        let name = project.name.clone();
        let path = project.path.clone();
        let open = self
            .open_states
            .get(&project.id)
            .copied()
            .unwrap_or_default();
        let is_worktree = project.worktree_info.is_some();
        // A worktree's own name can be anything (often the branch), so the row
        // says which repo it belongs to.
        let parent_name = self.search_keys[project_index].parent_name.clone();
        let folder_color = t.get_folder_color(project.folder_color);
        let branch = self
            .workspace
            .read(cx)
            .remote_snapshot(&project.id)
            .and_then(|s| s.git_status.as_ref())
            .and_then(|g| g.branch.clone());

        // Variant C treatment: a project open in *this* window gets a tinted
        // background + bold name + a bright accent eye; one closed everywhere is
        // dimmed with an eye-off; one open only in another window stays legible
        // and carries an "other window" marker (multi-window awareness).
        let closed_everywhere = !open.open_here && open.open_elsewhere == 0;
        let name_weight = if open.open_here {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::MEDIUM
        };
        let name_color = if closed_everywhere {
            t.text_muted
        } else {
            t.text_primary
        };

        selectable_list_item(
            ElementId::Name(format!("project-{}", display_index).into()),
            is_selected,
            &t,
        )
        .gap(px(12.0))
        .py(px(10.0))
        .border_b_1()
        .border_color(rgb(t.border))
        .when(closed_everywhere, |d| d.opacity(0.78))
        .when(open.open_here && !is_selected, |d| {
            d.bg(with_alpha(t.border_active, 0.07))
        })
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _window, cx| {
                this.state.selected_index = display_index;
                this.focus_selected(cx);
            }),
        )
        .on_hover(cx.listener(move |_this, hovered: &bool, _window, cx| {
            // Publish the hovered project so every window can ring-highlight its
            // matching panel; clearing happens centrally when the modal closes.
            if *hovered {
                set_hovered_project(Some(project_id.clone()), cx);
            }
        }))
        .child(
            // Folder icon with project color
            div()
                .w(px(20.0))
                .h(px(20.0))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    svg()
                        .path("icons/folder.svg")
                        .size(px(16.0))
                        .text_color(rgb(folder_color)),
                ),
        )
        .child(
            // Project info
            div()
                .flex_1()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .overflow_hidden()
                .child(
                    h_flex()
                        .gap(px(8.0))
                        .child(
                            h_flex()
                                .gap(px(4.0))
                                .text_size(ui_text(13.0, cx))
                                .when_some(parent_name, |d, parent| {
                                    d.child(
                                        div()
                                            .text_color(rgb(t.text_muted))
                                            .child(format!("{parent} ›")),
                                    )
                                })
                                .child(
                                    div()
                                        .font_weight(name_weight)
                                        .text_color(rgb(name_color))
                                        .child(name),
                                ),
                        )
                        .when(is_worktree, |d| d.child(badge("worktree", &t)))
                        .when_some(branch, |d, b| {
                            d.child(
                                h_flex()
                                    .gap(px(4.0))
                                    .items_center()
                                    .px(px(6.0))
                                    .py(px(1.0))
                                    .rounded(px(4.0))
                                    .bg(rgb(t.bg_secondary))
                                    .child(
                                        svg()
                                            .path("icons/git-branch.svg")
                                            .size(px(10.0))
                                            .text_color(rgb(t.term_green)),
                                    )
                                    .child(
                                        div()
                                            .text_size(ui_text_ms(cx))
                                            .text_color(rgb(t.text_secondary))
                                            .child(b),
                                    ),
                            )
                        }),
                )
                .child(
                    div()
                        .text_size(ui_text_ms(cx))
                        .text_color(rgb(t.text_muted))
                        .overflow_hidden()
                        .text_ellipsis()
                        .child(path),
                ),
        )
        .child(self.render_open_indicator(open, &t, cx))
    }

    /// Right-hand visibility indicator for a switcher row.
    ///
    /// - open in this window → bright accent eye (plus an "other window" marker
    ///   when it is also open elsewhere),
    /// - open only in another window → just the "other window" marker,
    /// - closed everywhere → a muted eye-off.
    fn render_open_indicator(
        &self,
        open: ProjectOpenState,
        t: &crate::theme::ThemeColors,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        h_flex()
            .gap(px(6.0))
            .items_center()
            // "Open in another window" marker (with a count when more than one).
            .when(open.open_elsewhere > 0, |d| {
                d.child(
                    h_flex()
                        .gap(px(2.0))
                        .items_center()
                        .child(
                            svg()
                                .path("icons/external-link.svg")
                                .size(px(13.0))
                                .text_color(rgb(t.text_secondary)),
                        )
                        .when(open.open_elsewhere > 1, |d| {
                            d.child(
                                div()
                                    .text_size(ui_text_ms(cx))
                                    .text_color(rgb(t.text_secondary))
                                    .child(open.open_elsewhere.to_string()),
                            )
                        }),
                )
            })
            // Primary eye / eye-off, shown when it carries meaning for this
            // window (suppressed for "open only elsewhere", where the marker
            // already tells the story).
            .when(open.open_here || open.open_elsewhere == 0, |d| {
                let on = open.open_here;
                d.child(
                    div()
                        .w(px(20.0))
                        .h(px(20.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            svg()
                                .path(if on {
                                    "icons/eye.svg"
                                } else {
                                    "icons/eye-off.svg"
                                })
                                .size(px(14.0))
                                .text_color(if on {
                                    rgb(t.border_active)
                                } else {
                                    rgb(t.text_muted)
                                }),
                        ),
                )
            })
    }
}

fn ranked_project_filter(
    keys: &[ProjectSearchKey],
    query: &str,
    matcher: &mut Matcher,
) -> Vec<FilterResult> {
    let query = query.trim();
    if query.is_empty() {
        return (0..keys.len()).map(FilterResult::new).collect();
    }

    let query = ProjectQuery::new(query);
    let mut scored: Vec<(usize, (i32, i32))> = keys
        .iter()
        .enumerate()
        .filter_map(|(index, key)| query.score(key, matcher).map(|score| (index, score)))
        .collect();

    scored.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    scored
        .into_iter()
        .map(|(index, _)| FilterResult::new(index))
        .collect()
}

/// Project visibility across every window, projected for a switcher row.
///
/// `windows` is the full set of `(WindowId, hidden_set)` pairs (main + extras).
/// A project is "open" in a window iff its id is absent from that window's
/// hidden set. `open_here` reflects the `here` window; `open_elsewhere` counts
/// the other windows where it is open.
/// Project → open state across every window, seen from the window the switcher
/// was opened from. Lets each row distinguish "open here" / "open in another
/// window" / "closed everywhere".
fn open_states_for(
    here: WindowId,
    ws: &Workspace,
    projects: &[ProjectData],
) -> HashMap<String, ProjectOpenState> {
    let data = ws.data();
    let mut windows: Vec<(WindowId, &HashSet<String>)> =
        vec![(WindowId::Main, &data.main_window.hidden_project_ids)];
    windows.extend(
        data.extra_windows
            .iter()
            .map(|w| (WindowId::Extra(w.id), &w.hidden_project_ids)),
    );
    projects
        .iter()
        .map(|p| (p.id.clone(), compute_open_state(&p.id, here, &windows)))
        .collect()
}

fn compute_open_state(
    project_id: &str,
    here: WindowId,
    windows: &[(WindowId, &HashSet<String>)],
) -> ProjectOpenState {
    let mut state = ProjectOpenState::default();
    for (id, hidden) in windows {
        if hidden.contains(project_id) {
            continue; // hidden in this window
        }
        if *id == here {
            state.open_here = true;
        } else {
            state.open_elsewhere += 1;
        }
    }
    state
}

fn new_matcher() -> Matcher {
    Matcher::new(Config::DEFAULT.match_paths())
}

/// Lowercase, then strip diacritics, so `zluty`, `žluty` and `Žlutý` compare
/// equal. Done by hand on both sides: nucleo's own normalization turns off as
/// soon as the query has one accented letter, and its table lacks some
/// capitals (`Ž`), which lowercasing first sidesteps.
fn fold(text: &str) -> String {
    text.to_lowercase()
        .chars()
        .map(nucleo_matcher::chars::normalize)
        .collect()
}

/// The directory every project lives under (`~/Developer`, typically), whose
/// letters must not take part in matching: any query spelled from them would
/// match the whole list. Falls back to the home directory when the projects
/// share nothing but the root.
fn shared_dir(projects: &[ProjectData], home: Option<&Path>) -> Option<PathBuf> {
    let mut paths = projects.iter().map(|project| Path::new(&project.path));
    let mut shared = paths.next()?.to_path_buf();
    for path in paths {
        while !path.starts_with(&shared) {
            if !shared.pop() {
                break;
            }
        }
    }
    if shared.parent().is_some() {
        Some(shared)
    } else {
        home.map(Path::to_path_buf)
    }
}

/// `path` below `shared`, or all of it when it lies elsewhere.
fn relative_path<'a>(path: &'a str, shared: Option<&Path>) -> std::borrow::Cow<'a, str> {
    match shared.and_then(|shared| Path::new(path).strip_prefix(shared).ok()) {
        Some(rest) => rest.to_string_lossy(),
        None => std::borrow::Cow::Borrowed(path),
    }
}

/// What a project is searched by, folded once when the switcher opens.
struct ProjectSearchKey {
    name: String,
    /// The path below the projects' shared directory.
    path: String,
    base_dir: String,
    /// A worktree's parent project name; empty for everything else.
    parent: String,
    /// The same, as written, for the row.
    parent_name: Option<String>,
    fuzzy_name: Utf32String,
    /// Name, parent name and path, for queries whose words land in different
    /// places.
    fuzzy_anywhere: Utf32String,
}

impl ProjectSearchKey {
    fn new(project: &ProjectData, parent_name: Option<String>, shared: Option<&Path>) -> Self {
        let name = fold(&project.name);
        let path = fold(&relative_path(&project.path, shared));
        let base_dir = fold(
            Path::new(&project.path)
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default(),
        );
        let parent = fold(parent_name.as_deref().unwrap_or_default());
        Self {
            fuzzy_name: Utf32String::from(name.as_str()),
            fuzzy_anywhere: Utf32String::from(format!("{name} {parent} {path}").as_str()),
            name,
            path,
            base_dir,
            parent,
            parent_name,
        }
    }
}

/// A search query, compiled once per keystroke and scored against every project.
struct ProjectQuery {
    folded: String,
    pattern: Pattern,
}

impl ProjectQuery {
    fn new(query: &str) -> Self {
        let folded = fold(query);
        Self {
            // Each whitespace-separated word is matched on its own, fuzzily.
            pattern: Pattern::new(
                &folded,
                CaseMatching::Ignore,
                Normalization::Smart,
                AtomKind::Fuzzy,
            ),
            folded,
        }
    }

    /// `(contiguous, fuzzy)`, compared in that order. Any contiguous hit
    /// (exact, prefix, substring) outranks every fuzzy-only one, so loosening
    /// the search never reshuffles a precise query; the fuzzy score only
    /// orders projects whose contiguous scores tie, and is the only thing
    /// that lets `rkt` find `rocket` or `acmerock` find `~/…/acme/rocket`.
    fn score(&self, key: &ProjectSearchKey, matcher: &mut Matcher) -> Option<(i32, i32)> {
        let contiguous = substring_match_score(key, &self.folded);
        let fuzzy = self.fuzzy_score(key, matcher);
        if contiguous == 0 && fuzzy.is_none() {
            return None;
        }
        Some((contiguous, fuzzy.unwrap_or(0)))
    }

    fn fuzzy_score(&self, key: &ProjectSearchKey, matcher: &mut Matcher) -> Option<i32> {
        let score = |haystack: &Utf32String, matcher: &mut Matcher| {
            self.pattern
                .score(haystack.slice(..), matcher)
                .map(|score| score as i32)
        };
        // Name hits count double: the name is what the user is looking at.
        let name = score(&key.fuzzy_name, matcher).map(|score| score * 2);
        // The words may be split between name and path, so the fallback
        // haystack holds both.
        let anywhere = score(&key.fuzzy_anywhere, matcher);
        name.max(anywhere)
    }
}

fn substring_match_score(key: &ProjectSearchKey, query: &str) -> i32 {
    let (name, path, base_dir) = (key.name.as_str(), key.path.as_str(), key.base_dir.as_str());

    let primary_score = [
        text_match_score(name, query, 700, 420, 220),
        if base_dir == name {
            None
        } else {
            text_match_score(base_dir, query, 650, 380, 200)
        },
    ]
    .into_iter()
    .flatten()
    .max()
    .unwrap_or(0);

    let best_segment_score = path
        .split(['/', '\\'])
        .filter(|segment| !segment.is_empty())
        .enumerate()
        .filter_map(|(depth, segment)| {
            text_match_score(segment, query, 240, 140, 70).map(|score| {
                let nested_bonus = ((depth as i32 + 1) * 18).min(90);
                let leaf_bonus = if segment == base_dir { 40 } else { 0 };
                score + nested_bonus + leaf_bonus
            })
        })
        .max()
        .unwrap_or(0);

    // A worktree's parent counts like its deepest path segment: `acme` lists
    // the worktrees, but below the `acme` project itself.
    let parent_score = text_match_score(&key.parent, query, 240, 140, 70)
        .map(|score| score + 90)
        .unwrap_or(0);
    let best_segment_score = best_segment_score.max(parent_score);

    let path_score = if path.contains(query) {
        let tail_bias = path
            .rfind(query)
            .map(|index| ((index as i32) * 40) / path.len().max(1) as i32)
            .unwrap_or(0);
        30 + tail_bias
    } else {
        0
    };

    primary_score + best_segment_score + path_score
}

fn text_match_score(
    text: &str,
    query: &str,
    exact_bonus: i32,
    prefix_bonus: i32,
    contains_bonus: i32,
) -> Option<i32> {
    if !text.contains(query) {
        return None;
    }

    let closeness_bonus = (24 - text.len().saturating_sub(query.len()) as i32).max(0);
    let score = if text == query {
        exact_bonus
    } else if text.starts_with(query) {
        prefix_bonus
    } else {
        contains_bonus
    } + closeness_bonus;

    Some(score)
}

impl Render for ProjectSwitcher {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        let focus_handle = self.focus_handle.clone();
        let config_width = self.state.config.width;
        let config_max_height = self.state.config.max_height;
        let config_title = self.state.config.title.clone();
        let config_subtitle = self.state.config.subtitle.clone();
        let empty_message = self.state.config.empty_message.clone();

        self.state.focus_search(window, cx);

        modal_backdrop("project-switcher-backdrop", &t)
            .track_focus(&focus_handle)
            .key_context("ProjectSwitcher")
            .items_center()
            .on_action(cx.listener(|this, _: &Cancel, _window, cx| {
                this.close(cx);
            }))
            // Tab is captured by a dedicated keybinding in the "ProjectSwitcher"
            // context (mod.rs), because gpui-component's Root binds `tab` to
            // focus navigation globally and would otherwise swallow it before it
            // reaches the on_key_down handler below.
            .on_action(cx.listener(|this, _: &JumpToProjectTerminal, _window, cx| {
                this.jump_into_selected(cx);
            }))
            // Space toggles visibility rather than typing into the search
            // input, so it has to be taken in the capture phase, before the
            // focused input sees it.
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                if event.keystroke.key == "space" && !event.keystroke.modifiers.modified() {
                    this.toggle_visibility_selected(cx);
                    cx.stop_propagation();
                }
            }))
            // Keys the input leaves alone (up/down, Enter) bubble up to here.
            // Escape arrives earlier, as the Cancel action above.
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                match handle_list_overlay_key(&mut this.state, event) {
                    ListOverlayAction::Close => this.close(cx),
                    ListOverlayAction::SelectPrev | ListOverlayAction::SelectNext => cx.notify(),
                    ListOverlayAction::Confirm => this.focus_selected(cx),
                    _ => {}
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _window, cx| this.close(cx)),
            )
            .child(
                modal_content("project-switcher-modal", &t)
                    .w(px(config_width))
                    .max_h(px(config_max_height))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(modal_header(
                        config_title,
                        config_subtitle,
                        &t,
                        cx,
                        cx.listener(|this, _, _window, cx| this.close(cx)),
                    ))
                    .children(self.state.search_row(&t, cx))
                    .child(
                        // Project list
                        div()
                            .id("project-list")
                            .flex_1()
                            .overflow_y_scroll()
                            .track_scroll(&self.state.scroll_handle)
                            .children(self.state.filtered.iter().enumerate().map(
                                |(display_idx, filter_result)| {
                                    self.render_project_row(display_idx, filter_result.index, cx)
                                },
                            ))
                            .when(self.state.is_empty(), |d| {
                                d.child(empty_state(empty_message.clone(), &t, cx))
                            }),
                    )
                    .child(keyboard_hints_footer(
                        &[
                            ("Enter", "focus"),
                            ("Tab", "go to terminal"),
                            ("Space", "toggle visibility"),
                            ("Esc", "close"),
                        ],
                        &t,
                    )),
            )
    }
}

impl_focusable!(ProjectSwitcher);

#[cfg(test)]
mod tests {
    use super::{
        ProjectQuery, ProjectSearchKey, compute_open_state, new_matcher, ranked_project_filter,
        relative_path, shared_dir,
    };
    use crate::terminal::shell_config::ShellType;
    use crate::theme::FolderColor;
    use crate::workspace::settings::HooksConfig;
    use crate::workspace::state::WindowId;
    use crate::workspace::state::{HookTerminalEntry, LayoutNode, ProjectData, WorktreeMetadata};
    use std::collections::{HashMap, HashSet};
    use std::path::Path;

    /// Stands in for the shared directory in single-project scoring tests.
    fn key(project: &ProjectData, parent_name: Option<&str>) -> ProjectSearchKey {
        let shared = Path::new("/Users/me");
        ProjectSearchKey::new(project, parent_name.map(str::to_string), Some(shared))
    }

    fn project_match_score(project: &ProjectData, query: &str) -> Option<(i32, i32)> {
        ProjectQuery::new(query).score(&key(project, None), &mut new_matcher())
    }

    /// Ranks like the switcher does, shared directory included.
    fn rank(items: &[ProjectData], query: &str) -> Vec<usize> {
        let shared = shared_dir(items, None);
        let keys: Vec<_> = items
            .iter()
            .map(|project| ProjectSearchKey::new(project, None, shared.as_deref()))
            .collect();
        ranked_project_filter(&keys, query, &mut new_matcher())
            .into_iter()
            .map(|result| result.index)
            .collect()
    }

    fn make_project(name: &str, path: &str) -> ProjectData {
        ProjectData {
            space_id: okena_core::spaces::default_space_id(),
            id: name.to_string(),
            name: name.to_string(),
            path: path.to_string(),
            layout: None::<LayoutNode>,
            terminal_names: HashMap::new(),
            status: None,
            hidden_terminals: HashMap::new(),
            worktree_info: None::<WorktreeMetadata>,
            worktree_ids: Vec::new(),
            task_ref: None,
            also_tasks: Vec::new(),
            repo_ids: Vec::new(),
            started_by: None,
            spec_change: None,
            knowledge_root: None,
            project_scan: None,
            task_draft: None,
            custom_session: None,
            agent_purpose: None,
            context_projects: Vec::new(),
            closed_at: None,
            agent_usage: None,
            agent: None,
            folder_color: FolderColor::default(),
            hooks: HooksConfig::default(),
            connection_id: None,
            service_terminals: HashMap::new(),
            agent_sessions: Default::default(),
            default_shell: None::<ShellType>,
            hook_terminals: HashMap::<String, HookTerminalEntry>::new(),
            pinned: false,
            last_activity_at: None,
            is_creating: false,
            is_closing: false,
            creating_progress: None,
            verification_runs: Vec::new(),
        }
    }

    #[test]
    fn prefers_project_name_over_generic_path_match() {
        let target = make_project("roj", "/home/user/projects/oss/roj");
        let generic = make_project("alpha", "/home/user/projects/oss/projects-alpha");

        let target_score = project_match_score(&target, "roj").unwrap();
        let generic_score = project_match_score(&generic, "roj").unwrap();

        assert!(target_score > generic_score);
    }

    #[test]
    fn prefers_more_nested_segment_matches() {
        let nested = make_project("alpha", "/home/user/projects/oss/roj");
        let shallow = make_project("alpha", "/roj/worktrees/demo");

        let nested_score = project_match_score(&nested, "roj").unwrap();
        let shallow_score = project_match_score(&shallow, "roj").unwrap();

        assert!(nested_score > shallow_score);
    }

    /// Open state must be derived per-window: "here", "another window", and
    /// "closed everywhere" are the three distinct cases the row renders.
    #[test]
    fn open_state_distinguishes_here_elsewhere_and_closed() {
        let here = WindowId::Main;
        let other = WindowId::Extra(uuid::Uuid::new_v4());
        // main (here): p_other + p_closed hidden; other: p_here + p_closed hidden.
        let main_hidden: HashSet<String> = ["p_other".to_string(), "p_closed".to_string()]
            .into_iter()
            .collect();
        let other_hidden: HashSet<String> = ["p_here".to_string(), "p_closed".to_string()]
            .into_iter()
            .collect();
        let windows = vec![(here, &main_hidden), (other, &other_hidden)];

        let here_only = compute_open_state("p_here", here, &windows);
        assert!(here_only.open_here && here_only.open_elsewhere == 0);

        let elsewhere_only = compute_open_state("p_other", here, &windows);
        assert!(!elsewhere_only.open_here && elsewhere_only.open_elsewhere == 1);

        let both = compute_open_state("p_both", here, &windows);
        assert!(both.open_here && both.open_elsewhere == 1);

        let closed = compute_open_state("p_closed", here, &windows);
        assert!(!closed.open_here && closed.open_elsewhere == 0);
    }

    /// Space toggles visibility through the workspace, and the event only
    /// lands after the frame that handled the keypress. If the rows kept the
    /// snapshot taken when the switcher opened, the toggle would change the
    /// state while the modal carried on showing the old one.
    #[gpui::test]
    fn open_state_follows_the_workspace_after_a_visibility_toggle(cx: &mut gpui::TestAppContext) {
        use crate::workspace::state::{WindowState, Workspace, WorkspaceData};
        use gpui::AppContext as _;

        let data = WorkspaceData {
            version: 1,
            agent_session_history: Default::default(),
            dismissed_worktree_paths: Vec::new(),
            projects: vec![make_project("p1", "/p1")],
            project_order: vec!["p1".to_string()],
            service_panel_heights: HashMap::new(),
            hook_panel_heights: HashMap::new(),
            folders: Vec::new(),
            main_window: WindowState::default(),
            extra_windows: Vec::new(),
        };
        let workspace = cx.new(|_cx| Workspace::new(data));
        let switcher =
            cx.new(|cx| super::ProjectSwitcher::new(WindowId::Main, workspace.clone(), cx));

        switcher.read_with(cx, |switcher, _cx| {
            assert!(switcher.open_states["p1"].open_here);
        });

        workspace.update(cx, |ws, cx| {
            ws.toggle_hidden(WindowId::Main, "p1", cx);
        });
        cx.run_until_parked();

        switcher.read_with(cx, |switcher, _cx| {
            assert!(
                !switcher.open_states["p1"].open_here,
                "row still reports the project as open after it was hidden"
            );
        });
    }

    #[test]
    fn matches_non_contiguous_abbreviation() {
        let rocket = make_project("rocket", "/Users/me/Developer/acme/rocket");
        let anvil = make_project("anvil", "/Users/me/Developer/acme/anvil");

        assert!(project_match_score(&rocket, "rkt").is_some());
        assert!(project_match_score(&anvil, "rkt").is_none());
    }

    /// A query can run from the path into the name (Space is the visibility
    /// toggle, so this is typed without one).
    #[test]
    fn matches_across_name_and_path() {
        let rocket = make_project("rocket", "/Users/me/Developer/acme/rocket");
        let anvil = make_project("anvil", "/Users/me/Developer/globex/anvil");

        assert!(project_match_score(&rocket, "acmerock").is_some());
        assert!(project_match_score(&anvil, "acmerock").is_none());
    }

    /// Every project lives under the same directory; its letters must not
    /// make a query match the whole list, fuzzily or as a substring.
    #[test]
    fn shared_directory_does_not_match_everything() {
        let items = vec![
            make_project("rocket", "/Users/me/Developer/acme/rocket"),
            make_project("anvil", "/Users/me/Developer/globex/anvil"),
        ];

        assert!(rank(&items, "usd").is_empty());
        assert!(rank(&items, "dvl").is_empty());
        assert!(rank(&items, "dev").is_empty());
        assert_eq!(rank(&items, "acme"), vec![0]);
    }

    #[test]
    fn shared_dir_is_the_common_ancestor_else_home() {
        let shared = |paths: &[&str], home: Option<&str>| {
            let items: Vec<_> = paths.iter().map(|p| make_project("p", p)).collect();
            shared_dir(&items, home.map(Path::new))
        };

        assert_eq!(
            shared(
                &["/Users/me/Developer/a/x", "/Users/me/Developer/b/y"],
                None
            ),
            Some(Path::new("/Users/me/Developer").to_path_buf())
        );
        // Component-wise: `/Users/me` is not an ancestor of `/Users/meow`.
        assert_eq!(
            shared(&["/Users/me/x", "/Users/meow/y"], None),
            Some(Path::new("/Users").to_path_buf())
        );
        assert_eq!(
            shared(&["/a/x", "/b/y"], Some("/Users/me")),
            Some(Path::new("/Users/me").to_path_buf())
        );
        assert_eq!(shared(&["/a/x", "/b/y"], None), None);
    }

    #[test]
    fn relative_path_strips_only_a_real_ancestor() {
        let me = Some(Path::new("/Users/me"));
        assert_eq!(relative_path("/Users/me/dev/x", me), "dev/x");
        assert_eq!(relative_path("/Users/meow/x", me), "/Users/meow/x");
        assert_eq!(relative_path("/opt/x", None), "/opt/x");
    }

    /// Whitespace alone (Shift+Space, a paste) filters nothing and keeps the
    /// recency order.
    #[test]
    fn whitespace_only_query_keeps_full_list() {
        let items = vec![make_project("a", "/a"), make_project("b", "/b")];

        assert_eq!(rank(&items, "   "), vec![0, 1]);
    }

    #[test]
    fn ignores_case_and_diacritics() {
        let project = make_project("Žlutý kůň", "/projects/kun");

        assert!(project_match_score(&project, "zluty").is_some());
        assert!(project_match_score(&project, "ZLUTY").is_some());
        // Diacritics typed only in part: the query has some, the name more.
        assert!(project_match_score(&project, "žluty").is_some());
        assert!(project_match_score(&project, "kůn").is_some());
    }

    /// A contiguous hit must outrank a project that only matches fuzzily, or
    /// loosening the search would reshuffle precise queries.
    #[test]
    fn exact_name_outranks_fuzzy_match() {
        let items = vec![
            make_project("oak-knife", "/projects/oak-knife"),
            make_project("okn", "/projects/okn"),
        ];

        assert_eq!(rank(&items, "okn"), vec![1, 0]);
    }

    /// Long queries give nucleo large scores; they still must not lift a
    /// fuzzy-only name above a contiguous hit that is only in the path.
    #[test]
    fn path_substring_outranks_long_fuzzy_name_match() {
        let items = vec![
            make_project("rocket-launch-pad", "/projects/rocket-launch-pad"),
            make_project("archive", "/projects/rocketlaunchpad/archive"),
        ];

        assert_eq!(rank(&items, "rocketlaunchpad"), vec![1, 0]);
    }

    /// A worktree's name can be anything, so its parent's name finds it,
    /// ranked below the parent project itself.
    #[test]
    fn parent_name_finds_worktrees_below_the_parent() {
        let parent = make_project("acme", "/Users/me/Developer/acme");
        let worktree = make_project("feature/login", "/Users/me/Developer/wt/login");
        let unrelated = make_project("globex", "/Users/me/Developer/globex");
        let mut matcher = new_matcher();
        let query = ProjectQuery::new("acme");

        let parent_score = query.score(&key(&parent, None), &mut matcher);
        let worktree_score = query.score(&key(&worktree, Some("Acme")), &mut matcher);
        let unrelated_score = query.score(&key(&unrelated, None), &mut matcher);

        assert!(worktree_score.is_some());
        assert!(parent_score > worktree_score);
        assert!(unrelated_score.is_none());
    }

    #[test]
    fn ranked_filter_sorts_best_match_first() {
        let items = vec![
            make_project("alpha", "/home/user/projects/oss/projects-alpha"),
            make_project("roj", "/home/user/projects/oss/roj"),
            make_project("beta", "/home/user/projects/oss/other"),
        ];

        // `beta` used to match through the shared `projects` directory; with
        // that stripped, only the two real hits remain.
        assert_eq!(rank(&items, "roj"), vec![1, 0]);
    }
}
