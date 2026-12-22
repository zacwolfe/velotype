//! Persistent app preferences and the preferences window.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::thread;
use std::time::Duration;

use futures::channel::oneshot;

use anyhow::Context as _;
use gpui::prelude::FluentBuilder;
use gpui::{AnyElement, *};
use serde::{Deserialize, Serialize};

use super::{VelotypeConfigDirs, read_recent_files};
use crate::components::single_line_input::{InputChanged, SingleLineInput, SingleLineOverflow};
use crate::components::{
    SaveDocument, ShortcutCategory, ShortcutCommand, ShortcutDefinition, append_shortcut_key,
    install_keybindings, normalize_shortcut_config, normalize_shortcut_keys, remove_shortcut_key,
    reset_shortcut_key, resolved_shortcut_keys, shortcut_conflict_for, shortcut_definitions,
    switch::{Switch, SwitchRow},
};
use crate::editor::search_match::SearchOptions;
use crate::fonts::{FontCatalog, FontPreferences, FontSettings, FontStackParseError};
use crate::i18n::{I18nManager, I18nStrings, language_id_for_locale_preferences};
use crate::theme::{Theme, ThemeCatalogEntry, ThemeManager};
use crate::window_chrome::{custom_titlebar_height, render_custom_titlebar};

/// Built-in dark theme used when a configured theme is absent or unavailable.
const DEFAULT_THEME_ID: &str = "velotype";
/// Language fallback for ordinary preference reads without locale detection.
const DEFAULT_LANGUAGE_ID: &str = "en-US";

/// Tab order is render order within the visible panel.
const TAB_KEYS: &[&str] = &[
    "prefs-tab-auto-updates",
    "prefs-tab-associate",
    "prefs-tab-startup-open",
    "prefs-tab-foreground",
    "prefs-tab-single-instance",
    "prefs-tab-theme",
    "prefs-tab-font-body",
    "prefs-tab-font-code",
    "prefs-tab-font-ui",
    "prefs-tab-image-paste-action",
    "prefs-tab-image-reveal-on-click",
    "prefs-tab-image-reveal-diagram-source",
    "prefs-tab-editor-reveal-source-on-focus",
    "prefs-tab-editor-show-table-headers",
    "prefs-tab-editor-tables-as-markdown",
    "prefs-tab-sidebar-files-visible",
    "prefs-tab-sidebar-outline-visible",
    "prefs-tab-statusbar-enabled",
    "prefs-tab-statusbar-word-count",
    "prefs-tab-statusbar-cursor-position",
    "prefs-tab-statusbar-sidebar-toggle",
    "prefs-tab-statusbar-mode-switch",
];

/// A user-configurable button shown in the status bar.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct StatusBarButton {
    /// Stable identifier for the configured button.
    pub id: String,
    /// Text displayed on the button.
    pub label: String,
    /// Action identifier stored with the button configuration.
    pub action_id: String,
}

/// Status bar visibility and component toggles.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StatusBarPreferences {
    /// Whether the status bar is visible.
    pub enabled: bool,
    /// Whether to display the document word count.
    pub show_word_count: bool,
    /// Whether to display the cursor's line and column.
    pub show_cursor_position: bool,
    /// Whether to display the workspace drawer toggle.
    pub show_sidebar_toggle: bool,
    /// Whether to display the source/rendered mode switch.
    pub show_mode_switch: bool,
    /// Additional button definitions retained in the preferences file.
    pub custom_buttons: Vec<StatusBarButton>,
}

impl Default for StatusBarPreferences {
    /// Enables the bar and all built-in items, with no custom buttons.
    fn default() -> Self {
        Self {
            enabled: true,
            show_word_count: true,
            show_cursor_position: true,
            show_sidebar_toggle: true,
            show_mode_switch: true,
            custom_buttons: Vec::new(),
        }
    }
}

/// Expanded/collapsed state of the sidebar drawer and its stacked sections.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WorkspacePreferences {
    pub(crate) drawer_open: bool,
    pub(crate) files_open: bool,
    pub(crate) outline_open: bool,
    pub(crate) files_visible: bool,
    pub(crate) outline_visible: bool,
}

impl Default for WorkspacePreferences {
    fn default() -> Self {
        Self {
            // False preserves today's first-run behavior (sidebar hidden).
            drawer_open: false,
            files_open: true,
            outline_open: true,
            files_visible: true,
            outline_visible: true,
        }
    }
}

/// Startup document selection stored in `config.toml`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StartupOpenPreference {
    /// Start with an empty document.
    NewFile,
    /// Try the first existing recent file, falling back to an empty document.
    LastOpenedFile,
}

impl StartupOpenPreference {
    /// Returns the stable TOML value for this startup mode.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::NewFile => "new_file",
            Self::LastOpenedFile => "last_opened_file",
        }
    }

    /// Parses a persisted value, using a new document for unrecognized values.
    fn from_str(value: &str) -> Self {
        match value {
            "last_opened_file" => Self::LastOpenedFile,
            _ => Self::NewFile,
        }
    }
}

/// Where pasted clipboard images should be stored before inserting Markdown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ImagePasteBehavior {
    /// Keep existing image paths; write clipboard image bytes into the paste root.
    None,
    /// Copy into the document directory, or the working directory for unsaved files.
    CopyToDocumentFolder,
    /// Copy into an `assets` subdirectory of the document or working directory.
    CopyToAssetsFolder,
    /// Copy into `<document-stem>.assets`, choosing an unused `untitle` name if unsaved.
    CopyToNamedAssetsFolder,
    /// Upload through the configured local PicGo server.
    UsePicGo,
}

const IMAGE_PASTE_OPTIONS: [ImagePasteBehavior; 5] = [
    ImagePasteBehavior::None,
    ImagePasteBehavior::CopyToDocumentFolder,
    ImagePasteBehavior::CopyToAssetsFolder,
    ImagePasteBehavior::CopyToNamedAssetsFolder,
    ImagePasteBehavior::UsePicGo,
];

/// Identifies which preferences dropdown trigger a recorded bound belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DropdownSlot {
    Startup,
    Foreground,
    SingleInstance,
    Theme,
    Image,
}

/// Number of dropdown triggers tracked across the preferences pages.
const DROPDOWN_SLOT_COUNT: usize = 5;
/// Space between a dropdown trigger and its floating panel.
const DROPDOWN_PANEL_GAP: f32 = 4.0;
/// Inner padding of a floating dropdown panel.
const DROPDOWN_PANEL_PADDING: f32 = 4.0;
/// Minimum width of a floating dropdown panel.
const DROPDOWN_PANEL_MIN_WIDTH: f32 = 180.0;
/// Estimated row height, matching `dropdown_item` min height plus highlight border.
const DROPDOWN_ROW_HEIGHT: f32 = 32.0;
/// Space between rows inside a floating dropdown panel.
const DROPDOWN_ROW_GAP: f32 = 4.0;
/// Minimum margin kept between a floating panel and the window edge.
const DROPDOWN_PANEL_MARGIN: f32 = 8.0;
/// Stable element id for the floating dropdown panel.
const DROPDOWN_OVERLAY_ID: &str = "preferences-dropdown-overlay";
/// Shared fixed width for preference switch and option rows. Wide enough to
/// keep the longest localized label, a 16px gap, and the row's control on one
/// line while still fitting inside the preferences panel viewport.
const PREFERENCE_ROW_WIDTH: f32 = 300.0;
/// Minimum space between a row's label and its right-aligned control.
const PREFERENCE_ROW_GAP: f32 = 16.0;
/// Minimum space between an Image row's label and its control column.
const IMAGE_ROW_GAP: f32 = 16.0;
/// Narrowest the shared Image control column may become.
const IMAGE_CONTROL_MIN_WIDTH: f32 = 132.0;
/// Intrinsic width of gpui's `Switch` in `src/components/switch.rs::Switch::render`.
const IMAGE_SWITCH_WIDTH: f32 = 36.0;
/// Widest the shared Image control column may grow to.
const IMAGE_CONTROL_MAX_WIDTH: f32 = 360.0;
/// Floor for the measured Image row width.
const IMAGE_ROW_MIN_WIDTH: f32 = 280.0;
/// Horizontal padding on each side of a row-level dropdown trigger.
const IMAGE_TRIGGER_PADDING_X: f32 = 12.0;
/// Space between the trigger's value text and its caret.
const IMAGE_TRIGGER_GAP: f32 = 8.0;
/// Measured width of the caret glyph plus its surrounding slack.
const IMAGE_TRIGGER_CARET_WIDTH: f32 = 10.0;
/// Horizontal scrollbar gutter the page scroller reserves with `pr(px(4.0))`.
/// `scroll_region` applies it on top of the page column's own padding.
const IMAGE_PAGE_HORIZONTAL_CHROME: f32 = 4.0;
/// Debug-selector prefix for a shortcut chip's remove control. The suffix is
/// `on` while the chip hovers and `off` while it is hidden and inactive, so
/// tests can assert the hover gate through the painted tree.
const SHORTCUT_REMOVE_DEBUG_PREFIX: &str = "shortcut-remove-state:";

/// Shared Image-row geometry: one fixed row width for every row, with the
/// paste-behavior dropdown, the PicGo URL input, and the reveal switches each
/// reserving a control width derived from their own label width and the shared
/// available row width. The shared width is still capped by the panel content
/// box so the rows line up across all image states.
#[derive(Clone, Copy, Debug, PartialEq)]
struct ImageRowGeometry {
    /// Total width of every Image row, identical across the rows and across
    /// the paste-behavior states so label left edges and control right edges
    /// line up.
    row_width: f32,
    /// Width of the paste-behavior dropdown trigger.
    paste_control_width: f32,
    /// Width of the PicGo URL input.
    picgo_control_width: f32,
    /// Width of the reveal switches.
    switch_control_width: f32,
}

impl DropdownSlot {
    /// Index used for the trigger bounds array.
    fn index(self) -> usize {
        match self {
            Self::Startup => 0,
            Self::Foreground => 1,
            Self::SingleInstance => 2,
            Self::Theme => 3,
            Self::Image => 4,
        }
    }
}

impl ImagePasteBehavior {
    /// Returns the stable TOML value for this image storage policy.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::CopyToDocumentFolder => "copy_to_document_folder",
            Self::CopyToAssetsFolder => "copy_to_assets_folder",
            Self::CopyToNamedAssetsFolder => "copy_to_named_assets_folder",
            Self::UsePicGo => "use_picgo",
        }
    }

    /// Parses a persisted policy, disabling file copying for unrecognized values.
    fn from_str(value: &str) -> Self {
        match value {
            "copy_to_document_folder" => Self::CopyToDocumentFolder,
            "copy_to_assets_folder" => Self::CopyToAssetsFolder,
            "copy_to_named_assets_folder" => Self::CopyToNamedAssetsFolder,
            "use_picgo" => Self::UsePicGo,
            _ => Self::None,
        }
    }

    /// A failed upload must fall back to a local policy, never retry PicGo.
    fn local_only(self) -> Self {
        if self == Self::UsePicGo {
            Self::None
        } else {
            self
        }
    }
}

/// The default loopback endpoint of PicGo's built-in server.
pub(crate) const DEFAULT_PICGO_SERVER_URL: &str = "http://127.0.0.1:36677";

/// User preferences persisted under the app config directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AppPreferences {
    /// Document selection policy used at startup.
    pub(crate) startup_open: StartupOpenPreference,
    /// Whether the app brings itself to the foreground on launch. This is the
    /// sole control for focus-stealing; the CLI detach flags affect only
    /// whether the launch command blocks, not foreground behavior.
    pub(crate) foreground_on_launch: bool,
    pub(crate) single_instance: bool,
    pub(crate) default_language_id: String,
    /// Selected built-in or imported theme identifier.
    pub(crate) default_theme_id: String,
    /// Whether table top rows receive header styling.
    pub(crate) show_table_headers: bool,
    /// Opt-in: when true, focusing a table shows its raw Markdown for text
    /// editing instead of the native per-cell grid; blurring reparses it back
    /// into the grid. Defaults to `false` so today's native cell editing is
    /// unchanged unless a user turns this on from the table context menu.
    pub(crate) edit_tables_as_markdown: bool,
    /// Storage policy for images inserted from the clipboard.
    /// Opt-in: when true, focusing (clicking or keyboard-selecting) a rich
    /// block reveals its inline Markdown delimiters for editing. Defaults to
    /// `false` so focused blocks stay rendered.
    pub(crate) reveal_source_on_focus: bool,
    /// Opt-in: when true, clicking a rendered image expands it to its raw
    /// Markdown source for editing. Defaults to `false` so clicking an image
    /// leaves it rendered.
    pub(crate) reveal_image_source_on_click: bool,
    /// Opt-in: when true, double-clicking a rendered diagram (math or Mermaid)
    /// block expands it to its raw Markdown source for editing. Defaults to
    /// `false` so diagrams stay rendered on double-click.
    pub(crate) reveal_diagram_source_on_double_click: bool,
    pub(crate) image_paste_behavior: ImagePasteBehavior,
    /// Last chosen local policy used when a PicGo upload fails.
    pub(crate) image_paste_fallback: ImagePasteBehavior,
    /// User-supplied loopback PicGo Server address.
    pub(crate) picgo_server_url: String,
    /// Whether new stable releases may be downloaded automatically after startup checks.
    pub(crate) auto_download_updates: bool,
    /// Command identifiers mapped to user-supplied shortcut lists.
    pub(crate) keybindings: BTreeMap<String, Vec<String>>,
    /// Status bar visibility, built-in items, and stored custom buttons.
    pub(crate) status_bar: StatusBarPreferences,
    /// Unresolved family lists for body, code, and UI text.
    pub(crate) fonts: FontPreferences,
    pub(crate) workspace: WorkspacePreferences,
    /// Find-bar options that persist across sessions.
    pub(crate) search: SearchPreferences,
}

impl Default for AppPreferences {
    /// Uses a new document, English, the dark theme, and built-in editor defaults.
    fn default() -> Self {
        Self {
            startup_open: StartupOpenPreference::NewFile,
            foreground_on_launch: true,
            single_instance: true,
            default_language_id: DEFAULT_LANGUAGE_ID.into(),
            default_theme_id: DEFAULT_THEME_ID.into(),
            show_table_headers: true,
            edit_tables_as_markdown: false,
            reveal_source_on_focus: false,
            reveal_image_source_on_click: false,
            reveal_diagram_source_on_double_click: false,
            image_paste_behavior: ImagePasteBehavior::None,
            image_paste_fallback: ImagePasteBehavior::None,
            picgo_server_url: DEFAULT_PICGO_SERVER_URL.into(),
            auto_download_updates: false,
            keybindings: BTreeMap::new(),
            status_bar: StatusBarPreferences::default(),
            fonts: FontPreferences::default(),
            workspace: WorkspacePreferences::default(),
            search: SearchPreferences::default(),
        }
    }
}

/// Find-bar options persisted in `config.toml` under `[search]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SearchPreferences {
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub regex: bool,
    /// Whether the bar reopens with the replace row showing.
    pub show_replace_row: bool,
}

impl Default for SearchPreferences {
    fn default() -> Self {
        Self {
            case_sensitive: false,
            whole_word: false,
            regex: false,
            show_replace_row: false,
        }
    }
}

impl SearchPreferences {
    /// The matcher-facing view of these options.
    pub(crate) fn options(&self) -> SearchOptions {
        SearchOptions {
            case_sensitive: self.case_sensitive,
            whole_word: self.whole_word,
            regex: self.regex,
        }
    }
}

/// In-memory visibility flags read by the status bar renderer.
struct StatusBarSettings {
    /// Visibility of the entire status bar.
    status_bar_enabled: bool,
    /// Visibility of the word count item.
    status_bar_show_word_count: bool,
    /// Visibility of the cursor position item.
    status_bar_show_cursor_position: bool,
    /// Visibility of the workspace drawer toggle.
    status_bar_show_sidebar_toggle: bool,
    /// Visibility of the source/rendered mode switch.
    status_bar_show_mode_switch: bool,
}

/// Runtime-accessible editor settings mirrored from [`AppPreferences`] so the
/// render path can read them without touching disk. Toggling persists the new
/// value back to the preferences file.
pub struct EditorSettings {
    /// Whether native tables style their top row as a header.
    show_table_headers: bool,
    edit_tables_as_markdown: bool,
    /// Status bar flags mirrored from persisted preferences.
    reveal_source_on_focus: bool,
    reveal_image_source_on_click: bool,
    reveal_diagram_source_on_double_click: bool,
    status_bar_settings: StatusBarSettings,
    workspace: WorkspacePreferences,
}

impl Global for EditorSettings {}

impl EditorSettings {
    /// Installs table styling and status bar flags, defaulting unreadable bar settings.
    pub fn init(
        cx: &mut App,
        show_table_headers: bool,
        edit_tables_as_markdown: bool,
        reveal_source_on_focus: bool,
        reveal_image_source_on_click: bool,
        reveal_diagram_source_on_double_click: bool,
    ) {
        let preferences = read_app_preferences().ok();
        let status_bar = preferences
            .as_ref()
            .map(|p| p.status_bar.clone())
            .unwrap_or_default();
        let workspace = preferences.map(|p| p.workspace).unwrap_or_default();
        Self::set_global(
            cx,
            show_table_headers,
            edit_tables_as_markdown,
            reveal_source_on_focus,
            reveal_image_source_on_click,
            reveal_diagram_source_on_double_click,
            &status_bar,
            &workspace,
        );
    }

    fn set_global(
        cx: &mut App,
        show_table_headers: bool,
        edit_tables_as_markdown: bool,
        reveal_source_on_focus: bool,
        reveal_image_source_on_click: bool,
        reveal_diagram_source_on_double_click: bool,
        status_bar: &StatusBarPreferences,
        workspace: &WorkspacePreferences,
    ) {
        cx.set_global(Self {
            show_table_headers,
            edit_tables_as_markdown,
            reveal_source_on_focus,
            reveal_image_source_on_click,
            reveal_diagram_source_on_double_click,
            status_bar_settings: StatusBarSettings {
                status_bar_enabled: status_bar.enabled,
                status_bar_show_word_count: status_bar.show_word_count,
                status_bar_show_cursor_position: status_bar.show_cursor_position,
                status_bar_show_sidebar_toggle: status_bar.show_sidebar_toggle,
                status_bar_show_mode_switch: status_bar.show_mode_switch,
            },
            workspace: workspace.clone(),
        });
    }

    /// Whether table top rows are styled as headers. Defaults to `true` when
    /// the global has not been installed (e.g. in unit tests).
    pub fn show_table_headers(cx: &App) -> bool {
        cx.try_global::<Self>()
            .map(|settings| settings.show_table_headers)
            .unwrap_or(true)
    }

    /// Updates table styling immediately and attempts to persist it, logging failures.
    pub fn set_show_table_headers(cx: &mut App, show_table_headers: bool) {
        let reveal_source_on_focus = Self::reveal_source_on_focus(cx);
        let reveal_image_source_on_click = Self::reveal_image_source_on_click(cx);
        let reveal_diagram_source_on_double_click = Self::reveal_diagram_source_on_double_click(cx);
        let edit_tables_as_markdown = Self::edit_tables_as_markdown(cx);
        let status_bar = Self::status_bar_preferences(cx);
        let workspace = Self::workspace_preferences(cx);
        Self::set_global(
            cx,
            show_table_headers,
            edit_tables_as_markdown,
            reveal_source_on_focus,
            reveal_image_source_on_click,
            reveal_diagram_source_on_double_click,
            &status_bar,
            &workspace,
        );
        match read_app_preferences() {
            Ok(mut preferences) => {
                preferences.show_table_headers = show_table_headers;
                if let Err(err) = save_app_preferences(&preferences) {
                    eprintln!("failed to save table header preference: {err}");
                }
            }
            Err(err) => eprintln!("failed to read table header preference: {err}"),
        }
    }

    /// Whether a focused table shows its raw Markdown for text editing
    /// instead of the native grid. Defaults to `false` when the global has
    /// not been installed (e.g. in unit tests), matching the default-off
    /// preference so tests never depend on the developer's own config.
    pub fn edit_tables_as_markdown(cx: &App) -> bool {
        cx.try_global::<Self>()
            .map(|settings| settings.edit_tables_as_markdown)
            .unwrap_or(false)
    }

    /// Opt-in: when true, focusing (clicking or keyboard-selecting) a rich
    /// block reveals its inline Markdown delimiters for editing. Defaults to
    /// `false` so focused blocks stay rendered.
    pub fn reveal_source_on_focus(cx: &App) -> bool {
        cx.try_global::<Self>()
            .map(|settings| settings.reveal_source_on_focus)
            .unwrap_or(false)
    }

    /// Opt-in: when true, clicking a rendered image expands it to its raw
    /// Markdown source for editing. Defaults to `false` so clicking an image
    /// leaves it rendered.
    pub fn reveal_image_source_on_click(cx: &App) -> bool {
        cx.try_global::<Self>()
            .map(|settings| settings.reveal_image_source_on_click)
            .unwrap_or(false)
    }

    /// Opt-in: when true, double-clicking a rendered diagram (math or Mermaid)
    /// block expands it to its raw Markdown source for editing. Defaults to
    /// `false` so diagrams stay rendered on double-click.
    pub fn reveal_diagram_source_on_double_click(cx: &App) -> bool {
        cx.try_global::<Self>()
            .map(|settings| settings.reveal_diagram_source_on_double_click)
            .unwrap_or(false)
    }

    pub fn set_edit_tables_as_markdown(cx: &mut App, edit_tables_as_markdown: bool) {
        let show_table_headers = Self::show_table_headers(cx);
        let reveal_source_on_focus = Self::reveal_source_on_focus(cx);
        let reveal_image_source_on_click = Self::reveal_image_source_on_click(cx);
        let reveal_diagram_source_on_double_click = Self::reveal_diagram_source_on_double_click(cx);
        let status_bar = Self::status_bar_preferences(cx);
        let workspace = Self::workspace_preferences(cx);
        Self::set_global(
            cx,
            show_table_headers,
            edit_tables_as_markdown,
            reveal_source_on_focus,
            reveal_image_source_on_click,
            reveal_diagram_source_on_double_click,
            &status_bar,
            &workspace,
        );

        // As with `set_workspace_preferences`, skip the disk write under test
        // so the suite never rewrites the developer's real config.toml. The
        // mirrored global above is what tests observe.
        if cfg!(test) {
            return;
        }

        match read_app_preferences() {
            Ok(mut preferences) => {
                preferences.edit_tables_as_markdown = edit_tables_as_markdown;
                if let Err(err) = save_app_preferences(&preferences) {
                    eprintln!("failed to save edit-tables-as-markdown preference: {err}");
                }
            }
            Err(err) => eprintln!("failed to read edit-tables-as-markdown preference: {err}"),
        }
    }

    /// Opt-in: when true, focusing (clicking or keyboard-selecting) a rich
    /// block reveals its inline Markdown delimiters for editing. Defaults to
    /// `false` so focused blocks stay rendered.
    #[allow(dead_code)]
    pub fn set_reveal_source_on_focus(cx: &mut App, reveal_source_on_focus: bool) {
        let show_table_headers = Self::show_table_headers(cx);
        let edit_tables_as_markdown = Self::edit_tables_as_markdown(cx);
        let status_bar = Self::status_bar_preferences(cx);
        let workspace = Self::workspace_preferences(cx);
        Self::set_global(
            cx,
            show_table_headers,
            edit_tables_as_markdown,
            reveal_source_on_focus,
            Self::reveal_image_source_on_click(cx),
            Self::reveal_diagram_source_on_double_click(cx),
            &status_bar,
            &workspace,
        );

        if cfg!(test) {
            return;
        }

        match read_app_preferences() {
            Ok(mut preferences) => {
                preferences.reveal_source_on_focus = reveal_source_on_focus;
                if let Err(err) = save_app_preferences(&preferences) {
                    eprintln!("failed to save reveal-source-on-focus preference: {err}");
                }
            }
            Err(err) => eprintln!("failed to read reveal-source-on-focus preference: {err}"),
        }
    }

    /// Opt-in: when true, clicking a rendered image expands it to its raw
    /// Markdown source for editing. Defaults to `false` so clicking an image
    /// leaves it rendered.
    #[allow(dead_code)]
    pub fn set_reveal_image_source_on_click(cx: &mut App, reveal_image_source_on_click: bool) {
        let show_table_headers = Self::show_table_headers(cx);
        let edit_tables_as_markdown = Self::edit_tables_as_markdown(cx);
        let status_bar = Self::status_bar_preferences(cx);
        let workspace = Self::workspace_preferences(cx);
        Self::set_global(
            cx,
            show_table_headers,
            edit_tables_as_markdown,
            Self::reveal_source_on_focus(cx),
            reveal_image_source_on_click,
            Self::reveal_diagram_source_on_double_click(cx),
            &status_bar,
            &workspace,
        );

        if cfg!(test) {
            return;
        }

        match read_app_preferences() {
            Ok(mut preferences) => {
                preferences.reveal_image_source_on_click = reveal_image_source_on_click;
                if let Err(err) = save_app_preferences(&preferences) {
                    eprintln!("failed to save reveal-image-source-on-click preference: {err}");
                }
            }
            Err(err) => eprintln!("failed to read reveal-image-source-on-click preference: {err}"),
        }
    }

    /// Opt-in: when true, double-clicking a rendered diagram (math or Mermaid)
    /// block expands it to its raw Markdown source for editing. Defaults to
    /// `false` so diagrams stay rendered on double-click.
    #[allow(dead_code)]
    pub fn set_reveal_diagram_source_on_double_click(
        cx: &mut App,
        reveal_diagram_source_on_double_click: bool,
    ) {
        let show_table_headers = Self::show_table_headers(cx);
        let edit_tables_as_markdown = Self::edit_tables_as_markdown(cx);
        let status_bar = Self::status_bar_preferences(cx);
        let workspace = Self::workspace_preferences(cx);
        Self::set_global(
            cx,
            show_table_headers,
            edit_tables_as_markdown,
            Self::reveal_source_on_focus(cx),
            Self::reveal_image_source_on_click(cx),
            reveal_diagram_source_on_double_click,
            &status_bar,
            &workspace,
        );

        if cfg!(test) {
            return;
        }

        match read_app_preferences() {
            Ok(mut preferences) => {
                preferences.reveal_diagram_source_on_double_click =
                    reveal_diagram_source_on_double_click;
                if let Err(err) = save_app_preferences(&preferences) {
                    eprintln!(
                        "failed to save reveal-diagram-source-on-double-click preference: {err}"
                    );
                }
            }
            Err(err) => {
                eprintln!("failed to read reveal-diagram-source-on-double-click preference: {err}")
            }
        }
    }

    /// Sidebar section state. Defaults to both sections open when the global
    /// has not been installed (e.g. in unit tests), so tests never depend on
    /// the developer's own config file.
    pub fn workspace_preferences(cx: &App) -> WorkspacePreferences {
        cx.try_global::<Self>()
            .map(|s| s.workspace.clone())
            .unwrap_or_default()
    }

    pub fn set_workspace_preferences(cx: &mut App, workspace: WorkspacePreferences) {
        let show_table_headers = Self::show_table_headers(cx);
        let edit_tables_as_markdown = Self::edit_tables_as_markdown(cx);
        let reveal_source_on_focus = Self::reveal_source_on_focus(cx);
        let reveal_image_source_on_click = Self::reveal_image_source_on_click(cx);
        let reveal_diagram_source_on_double_click = Self::reveal_diagram_source_on_double_click(cx);
        let status_bar = Self::status_bar_preferences(cx);
        Self::set_global(
            cx,
            show_table_headers,
            edit_tables_as_markdown,
            reveal_source_on_focus,
            reveal_image_source_on_click,
            reveal_diagram_source_on_double_click,
            &status_bar,
            &workspace,
        );

        // The write below resolves the real system config directory, and several
        // editor tests reach this setter through `toggle_workspace_drawer`. Left
        // unguarded, running the suite rewrites the developer's own
        // config.toml. The mirrored global above is what tests observe, so
        // skipping only the disk write keeps them meaningful.
        if cfg!(test) {
            return;
        }

        // Re-read before writing so this cannot clobber unrelated preferences
        // edited in the preferences window since startup.
        match read_app_preferences() {
            Ok(mut preferences) => {
                preferences.workspace = workspace;
                if let Err(err) = save_app_preferences(&preferences) {
                    eprintln!("failed to save workspace section preference: {err}");
                }
            }
            Err(err) => eprintln!("failed to read workspace section preference: {err}"),
        }
    }
    pub fn status_bar_preferences(cx: &App) -> StatusBarPreferences {
        cx.try_global::<Self>()
            .map(|s| StatusBarPreferences {
                enabled: s.status_bar_settings.status_bar_enabled,
                show_word_count: s.status_bar_settings.status_bar_show_word_count,
                show_cursor_position: s.status_bar_settings.status_bar_show_cursor_position,
                show_sidebar_toggle: s.status_bar_settings.status_bar_show_sidebar_toggle,
                show_mode_switch: s.status_bar_settings.status_bar_show_mode_switch,
                custom_buttons: Vec::new(),
            })
            .unwrap_or_default()
    }
}

/// TOML output shape for normalized app preferences.
#[derive(Serialize)]
struct PreferencesFile {
    /// Startup document selection table.
    startup: StartupPreferencesFile,
    /// Default UI language table.
    language: LanguagePreferencesFile,
    /// Default theme table.
    theme: ThemePreferencesFile,
    /// Editor behavior table.
    editor: EditorPreferencesFile,
    /// Optional background update download policy.
    updates: UpdatePreferencesFile,
    /// Status bar configuration table.
    status_bar: StatusBarPreferencesFile,
    workspace: WorkspacePreferencesFile,
    /// Normalized user shortcut overrides.
    keybindings: BTreeMap<String, Vec<String>>,
    /// Font family lists table.
    fonts: FontPreferencesFile,
    search: SearchPreferencesFile,
}

/// Persisted update policy; installation always requires an explicit click.
#[derive(Serialize)]
struct UpdatePreferencesFile {
    auto_download: bool,
}

/// Persisted font family lists, kept as user-editable strings.
#[derive(Serialize)]
struct FontPreferencesFile {
    /// Body text family list.
    body_stack: String,
    /// Code text family list.
    code_stack: String,
    /// Application UI family list.
    ui_stack: String,
}

impl From<&FontPreferences> for FontPreferencesFile {
    /// Copies unresolved font preferences into their TOML representation.
    fn from(value: &FontPreferences) -> Self {
        Self {
            body_stack: value.body_stack.clone(),
            code_stack: value.code_stack.clone(),
            ui_stack: value.ui_stack.clone(),
        }
    }
}

/// Persisted startup document policy.
#[derive(Serialize)]
struct StartupPreferencesFile {
    /// Serialized startup mode identifier.
    open: String,
    foreground_on_launch: bool,
    single_instance: bool,
}

/// Persisted editor rendering and paste settings.
#[derive(Serialize)]
struct EditorPreferencesFile {
    /// Whether to style the first table row as a header.
    show_table_headers: bool,
    edit_tables_as_markdown: bool,
    /// Serialized clipboard image storage policy.
    reveal_source_on_focus: bool,
    reveal_image_source_on_click: bool,
    reveal_diagram_source_on_double_click: bool,
    image_paste_behavior: String,
    /// Persisted local fallback policy for PicGo failures.
    image_paste_fallback: String,
    /// PicGo's local HTTP server URL.
    picgo_server_url: String,
}

/// Persisted default UI language selection.
#[derive(Serialize)]
struct LanguagePreferencesFile {
    /// Built-in or imported language identifier.
    default_language_id: String,
}

/// Persisted default theme selection.
#[derive(Serialize)]
struct ThemePreferencesFile {
    /// Built-in or imported theme identifier.
    default_theme_id: String,
}

/// TOML status bar settings, omitting an empty custom button list.
#[derive(Serialize)]
struct StatusBarPreferencesFile {
    /// Visibility of the entire bar.
    enabled: bool,
    /// Visibility of the word count.
    show_word_count: bool,
    /// Visibility of the cursor position.
    show_cursor_position: bool,
    /// Visibility of the workspace drawer toggle.
    show_sidebar_toggle: bool,
    /// Visibility of the source/rendered mode switch.
    show_mode_switch: bool,
    /// Stored custom button definitions.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    custom_buttons: Vec<StatusBarButton>,
}

impl From<&StatusBarPreferences> for StatusBarPreferencesFile {
    /// Copies visibility flags and custom buttons into the TOML output shape.
    fn from(value: &StatusBarPreferences) -> Self {
        Self {
            enabled: value.enabled,
            show_word_count: value.show_word_count,
            show_cursor_position: value.show_cursor_position,
            show_sidebar_toggle: value.show_sidebar_toggle,
            show_mode_switch: value.show_mode_switch,
            custom_buttons: value.custom_buttons.clone(),
        }
    }
}

#[derive(Serialize)]
struct WorkspacePreferencesFile {
    drawer_open: bool,
    files_open: bool,
    outline_open: bool,
    files_visible: bool,
    outline_visible: bool,
}

#[derive(Serialize)]
struct SearchPreferencesFile {
    case_sensitive: bool,
    whole_word: bool,
    regex: bool,
    show_replace_row: bool,
}

impl From<&SearchPreferences> for SearchPreferencesFile {
    fn from(value: &SearchPreferences) -> Self {
        Self {
            case_sensitive: value.case_sensitive,
            whole_word: value.whole_word,
            regex: value.regex,
            show_replace_row: value.show_replace_row,
        }
    }
}

impl From<&WorkspacePreferences> for WorkspacePreferencesFile {
    fn from(value: &WorkspacePreferences) -> Self {
        Self {
            drawer_open: value.drawer_open,
            files_open: value.files_open,
            outline_open: value.outline_open,
            files_visible: value.files_visible,
            outline_visible: value.outline_visible,
        }
    }
}

impl From<&AppPreferences> for PreferencesFile {
    /// Converts enum values and normalizes shortcuts for TOML serialization.
    fn from(value: &AppPreferences) -> Self {
        Self {
            startup: StartupPreferencesFile {
                open: value.startup_open.as_str().into(),
                foreground_on_launch: value.foreground_on_launch,
                single_instance: value.single_instance,
            },
            language: LanguagePreferencesFile {
                default_language_id: value.default_language_id.clone(),
            },
            theme: ThemePreferencesFile {
                default_theme_id: value.default_theme_id.clone(),
            },
            editor: EditorPreferencesFile {
                show_table_headers: value.show_table_headers,
                edit_tables_as_markdown: value.edit_tables_as_markdown,
                reveal_source_on_focus: value.reveal_source_on_focus,
                reveal_image_source_on_click: value.reveal_image_source_on_click,
                reveal_diagram_source_on_double_click: value.reveal_diagram_source_on_double_click,
                image_paste_behavior: value.image_paste_behavior.as_str().into(),
                image_paste_fallback: value.image_paste_fallback.local_only().as_str().into(),
                picgo_server_url: value.picgo_server_url.clone(),
            },
            status_bar: StatusBarPreferencesFile::from(&value.status_bar),
            updates: UpdatePreferencesFile {
                auto_download: value.auto_download_updates,
            },
            workspace: WorkspacePreferencesFile::from(&value.workspace),
            search: SearchPreferencesFile::from(&value.search),
            keybindings: normalize_shortcut_config(&value.keybindings),
            fonts: FontPreferencesFile::from(&value.fonts),
        }
    }
}

/// Reads system preferences without writing, using English for a missing language.
pub(crate) fn read_app_preferences() -> anyhow::Result<AppPreferences> {
    read_app_preferences_with_dirs(&VelotypeConfigDirs::from_system()?)
}

/// Reads preferences from the supplied root; missing or malformed TOML uses defaults.
pub(crate) fn read_app_preferences_with_dirs(
    dirs: &VelotypeConfigDirs,
) -> anyhow::Result<AppPreferences> {
    let path = dirs.app_config_file();
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(AppPreferences::default());
        }
        Err(err) => {
            return Err(err).with_context(|| format!("failed to read '{}'", path.display()));
        }
    };
    let Ok(value) = toml::from_str::<toml::Value>(&text) else {
        return Ok(AppPreferences::default());
    };

    Ok(app_preferences_from_toml_value(&value, DEFAULT_LANGUAGE_ID))
}

/// Loads and rewrites normalized preferences, detecting an unset language from locales.
pub(crate) fn load_or_create_app_preferences() -> anyhow::Result<AppPreferences> {
    let dirs = VelotypeConfigDirs::from_system()?;
    load_or_create_app_preferences_with_dirs_and_locales(&dirs, sys_locale::get_locales())
}

/// Decodes the `[keybindings]` table into user shortcut overrides.
///
/// Only an array that was empty *before* string filtering means the command is
/// explicitly unbound; a nonempty array with no usable string entries is
/// malformed and is dropped entirely so the platform defaults still apply.
fn decode_shortcut_keybindings(table: &toml::map::Map<String, toml::Value>) -> BTreeMap<String, Vec<String>> {
    table
        .iter()
        .filter_map(|(key, value)| {
            let entries = value.as_array()?;
            let keys = entries
                .iter()
                .filter_map(|value| value.as_str().map(str::to_string))
                .collect::<Vec<_>>();
            if !entries.is_empty() && keys.is_empty() {
                return None;
            }
            Some((key.clone(), keys))
        })
        .collect()
}

/// Extracts known settings with per-field defaults and independent font validation.
fn app_preferences_from_toml_value(
    value: &toml::Value,
    fallback_language_id: &str,
) -> AppPreferences {
    let startup_open = value
        .get("startup")
        .and_then(|startup| startup.get("open"))
        .and_then(|open| open.as_str())
        .map(StartupOpenPreference::from_str)
        .unwrap_or(StartupOpenPreference::NewFile);
    let foreground_on_launch = value
        .get("startup")
        .and_then(|startup| startup.get("foreground_on_launch"))
        .and_then(|value| value.as_bool())
        .unwrap_or(true);
    let single_instance = value
        .get("startup")
        .and_then(|startup| startup.get("single_instance"))
        .and_then(|value| value.as_bool())
        .unwrap_or(true);
    let default_language_id = value
        .get("language")
        .and_then(|language| language.get("default_language_id"))
        .and_then(|id| id.as_str())
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .unwrap_or(fallback_language_id)
        .to_string();
    let default_theme_id = value
        .get("theme")
        .and_then(|theme| theme.get("default_theme_id"))
        .and_then(|id| id.as_str())
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .unwrap_or(DEFAULT_THEME_ID)
        .to_string();
    let keybindings = value
        .get("keybindings")
        .and_then(|keybindings| keybindings.as_table())
        .map(decode_shortcut_keybindings)
        .map(|keybindings| normalize_shortcut_config(&keybindings))
        .unwrap_or_default();

    let show_table_headers = value
        .get("editor")
        .and_then(|editor| editor.get("show_table_headers"))
        .and_then(|value| value.as_bool())
        .unwrap_or(true);
    let edit_tables_as_markdown = value
        .get("editor")
        .and_then(|editor| editor.get("edit_tables_as_markdown"))
        .and_then(|value| value.as_bool())
        .unwrap_or(false);
    let reveal_source_on_focus = value
        .get("editor")
        .and_then(|editor| editor.get("reveal_source_on_focus"))
        .and_then(|value| value.as_bool())
        .unwrap_or(false);
    let reveal_image_source_on_click = value
        .get("editor")
        .and_then(|editor| editor.get("reveal_image_source_on_click"))
        .and_then(|value| value.as_bool())
        .unwrap_or(false);
    let reveal_diagram_source_on_double_click = value
        .get("editor")
        .and_then(|editor| editor.get("reveal_diagram_source_on_double_click"))
        .and_then(|value| value.as_bool())
        .unwrap_or(false);
    let image_paste_behavior = value
        .get("editor")
        .and_then(|editor| editor.get("image_paste_behavior"))
        .and_then(|value| value.as_str())
        .map(ImagePasteBehavior::from_str)
        .unwrap_or(ImagePasteBehavior::None);
    let image_paste_fallback = value
        .get("editor")
        .and_then(|editor| editor.get("image_paste_fallback"))
        .and_then(|value| value.as_str())
        .map(ImagePasteBehavior::from_str)
        .unwrap_or(image_paste_behavior)
        .local_only();
    let picgo_server_url = value
        .get("editor")
        .and_then(|editor| editor.get("picgo_server_url"))
        .and_then(|value| value.as_str())
        .filter(|value| !value.trim().is_empty())
        .unwrap_or(DEFAULT_PICGO_SERVER_URL)
        .to_string();

    let status_bar = value
        .get("status_bar")
        .map(|sb| {
            let enabled = sb.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true);
            let show_word_count = sb
                .get("show_word_count")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let show_cursor_position = sb
                .get("show_cursor_position")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let show_sidebar_toggle = sb
                .get("show_sidebar_toggle")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let show_mode_switch = sb
                .get("show_mode_switch")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let custom_buttons = sb
                .get("custom_buttons")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|item| {
                            let id = item.get("id")?.as_str()?.to_string();
                            let label = item.get("label")?.as_str()?.to_string();
                            Some(StatusBarButton {
                                id,
                                label,
                                action_id: item
                                    .get("action_id")
                                    .and_then(|a| a.as_str())
                                    .unwrap_or("")
                                    .to_string(),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            StatusBarPreferences {
                enabled,
                show_word_count,
                show_cursor_position,
                show_sidebar_toggle,
                show_mode_switch,
                custom_buttons,
            }
        })
        .unwrap_or_default();

    let default_fonts = FontPreferences::default();
    let font_value = |key: &str, fallback: &str| {
        let candidate = value
            .get("fonts")
            .and_then(|fonts| fonts.get(key))
            .and_then(|value| value.as_str())
            .unwrap_or(fallback);
        if crate::fonts::parse_font_stack(candidate).is_ok() {
            candidate.to_string()
        } else {
            fallback.to_string()
        }
    };
    let fonts = FontPreferences {
        body_stack: font_value("body_stack", &default_fonts.body_stack),
        code_stack: font_value("code_stack", &default_fonts.code_stack),
        ui_stack: font_value("ui_stack", &default_fonts.ui_stack),
    };
    let workspace = value
        .get("workspace")
        .map(|workspace| {
            let drawer_open = workspace
                .get("drawer_open")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let files_open = workspace
                .get("files_open")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let outline_open = workspace
                .get("outline_open")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let files_visible = workspace
                .get("files_visible")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let outline_visible = workspace
                .get("outline_visible")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            WorkspacePreferences {
                drawer_open,
                files_open,
                outline_open,
                files_visible,
                outline_visible,
            }
        })
        .unwrap_or_default();

    let search = value
        .get("search")
        .map(|search| SearchPreferences {
            case_sensitive: search
                .get("case_sensitive")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            whole_word: search
                .get("whole_word")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            regex: search
                .get("regex")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            show_replace_row: search
                .get("show_replace_row")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
        })
        .unwrap_or_default();

    AppPreferences {
        startup_open,
        foreground_on_launch,
        single_instance,
        default_language_id,
        default_theme_id,
        show_table_headers,
        edit_tables_as_markdown,
        reveal_source_on_focus,
        reveal_image_source_on_click,
        reveal_diagram_source_on_double_click,
        image_paste_behavior,
        image_paste_fallback,
        picgo_server_url,
        auto_download_updates: value
            .get("updates")
            .and_then(|updates| updates.get("auto_download"))
            .and_then(toml::Value::as_bool)
            .unwrap_or(false),
        keybindings,
        status_bar,
        fonts,
        workspace,
        search,
    }
}

/// Maps preferred system locales to a supported built-in language.
fn detected_language_id_from_locales<I, S>(locales: I) -> &'static str
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    language_id_for_locale_preferences(locales)
}

/// Loads or repairs preferences using locale fallback, then saves the normalized result.
fn load_or_create_app_preferences_with_dirs_and_locales<I, S>(
    dirs: &VelotypeConfigDirs,
    locales: I,
) -> anyhow::Result<AppPreferences>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let detected_language_id = detected_language_id_from_locales(locales);
    let path = dirs.app_config_file();
    let preferences = match std::fs::read_to_string(&path) {
        Ok(text) => toml::from_str::<toml::Value>(&text)
            .map(|value| app_preferences_from_toml_value(&value, detected_language_id))
            .unwrap_or_else(|_| AppPreferences {
                default_language_id: detected_language_id.into(),
                ..AppPreferences::default()
            }),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => AppPreferences {
            default_language_id: detected_language_id.into(),
            ..AppPreferences::default()
        },
        Err(err) => {
            return Err(err).with_context(|| format!("failed to read '{}'", path.display()));
        }
    };
    save_app_preferences_with_dirs(&preferences, dirs)?;
    Ok(preferences)
}

/// Writes normalized preferences to the platform configuration directory.
pub(crate) fn save_app_preferences(preferences: &AppPreferences) -> anyhow::Result<()> {
    save_app_preferences_with_dirs(preferences, &VelotypeConfigDirs::from_system()?)
}

/// Creates the config directory as needed and writes pretty-printed TOML preferences.
pub(crate) fn save_app_preferences_with_dirs(
    preferences: &AppPreferences,
    dirs: &VelotypeConfigDirs,
) -> anyhow::Result<()> {
    let path = dirs.app_config_file();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create '{}'", parent.display()))?;
    }
    let text = toml::to_string_pretty(&PreferencesFile::from(preferences))?;
    std::fs::write(&path, text).with_context(|| format!("failed to write '{}'", path.display()))
}

/// Returns the first history path that is a file, without checking its extension.
/// Unreadable history yields no startup file.
pub(crate) fn first_existing_recent_markdown_file() -> Option<PathBuf> {
    let recent_files = read_recent_files().ok()?;
    recent_files.into_iter().find(|path| path.is_file())
}

/// Activates and persists a recognized language, returning whether its ID changed.
/// Unknown IDs return `false`; persistence errors occur after runtime selection.
pub(crate) fn apply_configured_language(cx: &mut App, language_id: &str) -> anyhow::Result<bool> {
    let mut applied = false;
    let changed = cx.update_global::<I18nManager, _>(|i18n_manager, _cx| {
        let changed = i18n_manager.set_language_by_id(language_id);
        applied = changed || i18n_manager.current_language_id() == language_id;
        changed
    });
    if !applied {
        return Ok(false);
    }
    update_app_preferences(|preferences| {
        preferences.default_language_id = language_id.into();
    })?;
    Ok(changed)
}

/// Activates and persists a theme, returning `true` for any recognized ID.
/// Persistence errors occur after runtime selection; unknown IDs return `false`.
pub(crate) fn apply_configured_theme(cx: &mut App, theme_id: &str) -> anyhow::Result<bool> {
    let mut applied = false;
    let changed = cx.update_global::<ThemeManager, _>(|theme_manager, _cx| {
        let changed = theme_manager.set_theme_by_id(theme_id);
        applied = changed || theme_manager.current_theme_id() == theme_id;
        changed
    });
    if !applied {
        return Ok(false);
    }
    update_app_preferences(|preferences| {
        preferences.default_theme_id = theme_id.into();
    })?;
    Ok(changed)
}

/// Imports and activates a language pack, then persists its ID as the default.
pub(crate) fn import_language_config_and_select(
    cx: &mut App,
    path: impl AsRef<std::path::Path>,
) -> anyhow::Result<String> {
    let imported_id = cx.update_global::<I18nManager, _>(|i18n_manager, _cx| {
        i18n_manager.import_language_config(path)
    })?;
    update_app_preferences(|preferences| {
        preferences.default_language_id = imported_id.clone();
    })?;
    Ok(imported_id)
}

/// Imports and activates a theme pack, then persists its ID as the default.
pub(crate) fn import_theme_config_and_select(
    cx: &mut App,
    path: impl AsRef<std::path::Path>,
) -> anyhow::Result<String> {
    let imported_id = cx.update_global::<ThemeManager, _>(|theme_manager, _cx| {
        theme_manager.import_theme_config(path)
    })?;
    update_app_preferences(|preferences| {
        preferences.default_theme_id = imported_id.clone();
    })?;
    Ok(imported_id)
}

/// Persists editable window settings while retaining language and table-header settings.
pub(crate) fn save_preferences_from_window(
    startup_open: StartupOpenPreference,
    foreground_on_launch: bool,
    single_instance: bool,
    default_theme_id: &str,
    image_paste_behavior: ImagePasteBehavior,
    image_paste_fallback: ImagePasteBehavior,
    picgo_server_url: &str,
    auto_download_updates: bool,
    show_table_headers: bool,
    edit_tables_as_markdown: bool,
    reveal_source_on_focus: bool,
    reveal_image_source_on_click: bool,
    reveal_diagram_source_on_double_click: bool,
    files_visible: bool,
    outline_visible: bool,
    keybindings: BTreeMap<String, Vec<String>>,
    status_bar: &StatusBarPreferences,
    fonts: &FontPreferences,
) -> anyhow::Result<AppPreferences> {
    let dirs = VelotypeConfigDirs::from_system()?;
    save_preferences_from_window_with_dirs(
        startup_open,
        foreground_on_launch,
        single_instance,
        default_theme_id,
        image_paste_behavior,
        image_paste_fallback,
        picgo_server_url,
        auto_download_updates,
        show_table_headers,
        edit_tables_as_markdown,
        reveal_source_on_focus,
        reveal_image_source_on_click,
        reveal_diagram_source_on_double_click,
        files_visible,
        outline_visible,
        keybindings,
        status_bar,
        fonts,
        &dirs,
    )
}

/// Updates window-owned fields in the supplied config root and returns the saved values.
fn save_preferences_from_window_with_dirs(
    startup_open: StartupOpenPreference,
    foreground_on_launch: bool,
    single_instance: bool,
    default_theme_id: &str,
    image_paste_behavior: ImagePasteBehavior,
    image_paste_fallback: ImagePasteBehavior,
    picgo_server_url: &str,
    auto_download_updates: bool,
    show_table_headers: bool,
    edit_tables_as_markdown: bool,
    reveal_source_on_focus: bool,
    reveal_image_source_on_click: bool,
    reveal_diagram_source_on_double_click: bool,
    files_visible: bool,
    outline_visible: bool,
    keybindings: BTreeMap<String, Vec<String>>,
    status_bar: &StatusBarPreferences,
    fonts: &FontPreferences,
    dirs: &VelotypeConfigDirs,
) -> anyhow::Result<AppPreferences> {
    let mut preferences =
        load_or_create_app_preferences_with_dirs_and_locales(dirs, sys_locale::get_locales())?;
    preferences.startup_open = startup_open;
    preferences.foreground_on_launch = foreground_on_launch;
    preferences.single_instance = single_instance;
    preferences.default_theme_id = default_theme_id.into();
    preferences.image_paste_behavior = image_paste_behavior;
    preferences.image_paste_fallback = image_paste_fallback.local_only();
    preferences.picgo_server_url = picgo_server_url.to_string();
    preferences.auto_download_updates = auto_download_updates;
    preferences.show_table_headers = show_table_headers;
    preferences.edit_tables_as_markdown = edit_tables_as_markdown;
    preferences.reveal_source_on_focus = reveal_source_on_focus;
    preferences.reveal_image_source_on_click = reveal_image_source_on_click;
    preferences.reveal_diagram_source_on_double_click = reveal_diagram_source_on_double_click;
    preferences.workspace.files_visible = files_visible;
    preferences.workspace.outline_visible = outline_visible;
    preferences.keybindings = normalize_shortcut_config(&keybindings);
    preferences.status_bar = status_bar.clone();
    preferences.fonts = fonts.clone();
    save_app_preferences_with_dirs(&preferences, dirs)?;
    Ok(preferences)
}

/// Saves the visible draft through either the system config root or a test override.
fn save_preferences_from_view(
    view: &PreferencesWindow,
    dirs: Option<&VelotypeConfigDirs>,
) -> anyhow::Result<AppPreferences> {
    let status_bar = StatusBarPreferences {
        enabled: view.status_bar_enabled,
        show_word_count: view.status_bar_show_word_count,
        show_cursor_position: view.status_bar_show_cursor_position,
        show_sidebar_toggle: view.status_bar_show_sidebar_toggle,
        show_mode_switch: view.status_bar_show_mode_switch,
        custom_buttons: Vec::new(),
    };
    let keybindings = view.keybindings.clone();
    match dirs {
        Some(dirs) => save_preferences_from_window_with_dirs(
            view.startup_open,
            view.foreground_on_launch,
            view.single_instance,
            &view.selected_theme_id,
            view.image_paste_behavior,
            view.image_paste_fallback,
            &view.picgo_server_url,
            view.auto_download_updates,
            view.show_table_headers,
            view.edit_tables_as_markdown,
            view.reveal_source_on_focus,
            view.reveal_image_source_on_click,
            view.reveal_diagram_source_on_double_click,
            view.files_visible,
            view.outline_visible,
            keybindings,
            &status_bar,
            &view.fonts,
            dirs,
        ),
        None => save_preferences_from_window(
            view.startup_open,
            view.foreground_on_launch,
            view.single_instance,
            &view.selected_theme_id,
            view.image_paste_behavior,
            view.image_paste_fallback,
            &view.picgo_server_url,
            view.auto_download_updates,
            view.show_table_headers,
            view.edit_tables_as_markdown,
            view.reveal_source_on_focus,
            view.reveal_image_source_on_click,
            view.reveal_diagram_source_on_double_click,
            view.files_visible,
            view.outline_visible,
            keybindings,
            &status_bar,
            &view.fonts,
        ),
    }
}

/// Loads normalized preferences, applies one mutation, and saves the result.
fn update_app_preferences(
    update: impl FnOnce(&mut AppPreferences),
) -> anyhow::Result<AppPreferences> {
    let mut preferences = load_or_create_app_preferences()?;
    update(&mut preferences);
    save_app_preferences(&preferences)?;
    Ok(preferences)
}

/// Preferences page currently displayed in the navigation pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PreferencesNav {
    /// Application update download policy.
    Settings,
    /// Startup document selection.
    File,
    /// Theme selection and font family lists.
    Theme,
    /// Clipboard image storage policy.
    Image,
    /// Editor behavior toggles.
    Editor,
    /// Files and outline visibility switches.
    Sidebar,
    /// Keyboard shortcut overrides.
    Shortcuts,
    /// Status bar visibility controls.
    StatusBar,
}

/// One scrollable region whose offset the keyboard reveal logic owns. Every
/// preferences page gets a `Page` region, and the floating dropdown overlay
/// gets a `Dropdown` region.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScrollRegion {
    /// The value panel of a preferences page.
    Page(PreferencesNav),
    /// The floating dropdown overlay list.
    Dropdown,
}

impl ScrollRegion {
    /// Stable div id (and scroll-handle key) of the region's scrolling
    /// container. Shared by the builder, the tab-stop recording, and the
    /// reveal logic so the three can never drift apart.
    fn id(&self) -> &'static str {
        match self {
            ScrollRegion::Page(PreferencesNav::Settings) => "preferences-settings-scroll",
            ScrollRegion::Page(PreferencesNav::File) => "preferences-file-scroll",
            ScrollRegion::Page(PreferencesNav::Theme) => "preferences-theme-scroll",
            ScrollRegion::Page(PreferencesNav::Image) => "preferences-image-scroll",
            ScrollRegion::Page(PreferencesNav::Editor) => "preferences-editor-scroll",
            ScrollRegion::Page(PreferencesNav::Sidebar) => "preferences-sidebar-scroll",
            ScrollRegion::Page(PreferencesNav::Shortcuts) => "preferences-shortcuts-scroll",
            ScrollRegion::Page(PreferencesNav::StatusBar) => "preferences-statusbar-scroll",
            ScrollRegion::Dropdown => DROPDOWN_OVERLAY_ID,
        }
    }
}

/// Painted window-space bounds of a preference row's direct children, in
/// child order: the label and then the right-aligned control.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct PreferenceRowChildren {
    label: Bounds<Pixels>,
    control: Bounds<Pixels>,
}

/// Window-space bounds of one tab target plus the scroll region that owns it,
/// recorded while the target's page renders. `reveal_tab` uses the region to
/// find the scroller handle without consulting `self.nav`.
#[derive(Clone, Copy, Debug)]
struct TabStop {
    bounds: Bounds<Pixels>,
    region: Option<ScrollRegion>,
}

/// Non-uploading connectivity check for the configured local PicGo Server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PicGoStatus {
    Checking,
    Available,
    Legacy,
    Unavailable,
}

/// Checks body, code, and UI availability; syntax errors are handled separately.
fn font_uses_system_default(fonts: &FontPreferences, catalog: &FontCatalog) -> [bool; 3] {
    [
        FontSettings::stack_uses_system_default(&fonts.body_stack, catalog, std::env::consts::OS)
            .unwrap_or(false),
        FontSettings::stack_uses_system_default(&fonts.code_stack, catalog, std::env::consts::OS)
            .unwrap_or(false),
        FontSettings::stack_uses_system_default(&fonts.ui_stack, catalog, std::env::consts::OS)
            .unwrap_or(false),
    ]
}

/// Independent preferences window view.
pub(crate) struct PreferencesWindow {
    /// Active page in the navigation pane.
    nav: PreferencesNav,
    /// Draft startup document policy.
    startup_open: StartupOpenPreference,
    foreground_on_launch: bool,
    single_instance: bool,
    selected_theme_id: String,
    /// Draft clipboard image storage policy.
    image_paste_behavior: ImagePasteBehavior,
    /// Local policy to use if PicGo cannot upload a batch.
    image_paste_fallback: ImagePasteBehavior,
    /// Draft PicGo Server URL, edited in a separate input.
    picgo_server_url: String,
    /// Draft automatic download policy and its last saved value.
    auto_download_updates: bool,
    saved_auto_download_updates: bool,
    /// Effective OS association state, independent of the unsaved preference draft.
    file_associations: FileAssociationStatus,
    /// Keeps the current check alive without doing OS work during rendering.
    file_association_task: Option<Task<()>>,
    /// Draft shortcut overrides.
    show_table_headers: bool,
    edit_tables_as_markdown: bool,
    reveal_source_on_focus: bool,
    reveal_image_source_on_click: bool,
    reveal_diagram_source_on_double_click: bool,
    keybindings: BTreeMap<String, Vec<String>>,
    /// Startup policy at the last successful save.
    saved_startup_open: StartupOpenPreference,
    saved_foreground_on_launch: bool,
    saved_single_instance: bool,
    saved_theme_id: String,
    /// Image policy at the last successful save.
    saved_image_paste_behavior: ImagePasteBehavior,
    /// Saved fallback and server address for dirty-state comparison.
    saved_image_paste_fallback: ImagePasteBehavior,
    saved_picgo_server_url: String,
    /// Result of the latest local PicGo Server probe.
    picgo_status: PicGoStatus,
    /// Discards results from checks started before the latest URL change.
    picgo_check_generation: u64,
    /// Cancels superseded checks while the address field is being edited.
    picgo_check_task: Option<Task<()>>,
    /// Shortcut overrides used as the dirty-state baseline.
    saved_show_table_headers: bool,
    saved_edit_tables_as_markdown: bool,
    saved_reveal_source_on_focus: bool,
    saved_reveal_image_source_on_click: bool,
    saved_reveal_diagram_source_on_double_click: bool,
    saved_files_visible: bool,
    saved_outline_visible: bool,
    saved_keybindings: BTreeMap<String, Vec<String>>,
    /// Theme catalog snapshot captured when this window opens.
    theme_options: Vec<ThemeCatalogEntry>,
    /// Window-level focus target and shortcut recording receiver.
    focus_handle: FocusHandle,
    /// Whether startup policy options are expanded.
    startup_dropdown_open: bool,
    foreground_dropdown_open: bool,
    single_instance_dropdown_open: bool,
    theme_dropdown_open: bool,
    /// Whether image storage options are expanded.
    image_dropdown_open: bool,
    /// Last painted window-space bounds of each dropdown trigger, indexed by `DropdownSlot`.
    dropdown_trigger_bounds: Rc<RefCell<[Option<Bounds<Pixels>>; DROPDOWN_SLOT_COUNT]>>,
    /// Last painted window-space bounds of the open dropdown's rows, in row
    /// order inside the overlay list.
    dropdown_row_bounds: Rc<RefCell<Vec<Bounds<Pixels>>>>,
    dropdown_highlight: usize,
    /// Command awaiting a replacement keystroke.
    recording_shortcut: Option<ShortcutCommand>,
    /// Localized invalid-key or conflict message for shortcut recording.
    shortcut_error: Option<String>,
    /// Keystroke chip currently under the pointer, as `(row, key)` indices.
    /// Drives the chip's remove control between hidden/inactive and clickable.
    hovered_shortcut_chip: Option<(usize, usize)>,
    /// Last painted window-space bounds of each shortcut chip, keyed by
    /// `(row, key)` indices. Used to check whether the pointer is still
    /// physically inside a chip when a hover-end arrives for a non-mouse
    /// reason (keyboard input suppresses hover in the hit-testing modality).
    /// Cleared at the start of every `render` and repopulated by the frame's
    /// prepaint, so it only ever describes the chips painted last frame.
    shortcut_chip_bounds: Rc<RefCell<std::collections::HashMap<(usize, usize), Bounds<Pixels>>>>,
    /// Draft visibility of the status bar.
    status_bar_enabled: bool,
    /// Draft visibility of word count.
    status_bar_show_word_count: bool,
    /// Draft visibility of cursor position.
    status_bar_show_cursor_position: bool,
    /// Draft visibility of the workspace toggle.
    status_bar_show_sidebar_toggle: bool,
    /// Draft visibility of the view-mode switch.
    status_bar_show_mode_switch: bool,
    /// Draft visibility of the files pane.
    pub(crate) files_visible: bool,
    /// Draft visibility of the outline pane.
    pub(crate) outline_visible: bool,
    /// Saved bar visibility for dirty-state comparison.
    saved_status_bar_enabled: bool,
    /// Saved word-count visibility for dirty-state comparison.
    saved_status_bar_show_word_count: bool,
    /// Saved cursor-position visibility for dirty-state comparison.
    saved_status_bar_show_cursor_position: bool,
    /// Saved workspace-toggle visibility for dirty-state comparison.
    saved_status_bar_show_sidebar_toggle: bool,
    /// Saved mode-switch visibility for dirty-state comparison.
    saved_status_bar_show_mode_switch: bool,
    /// Draft family lists synchronized from the text inputs.
    fonts: FontPreferences,
    /// Font family lists at the last successful save.
    saved_fonts: FontPreferences,
    /// Available family snapshot used to validate local availability.
    font_catalog: FontCatalog,
    /// Flags for stacks with no available requested family, in body, code, UI order.
    font_uses_system_default: [bool; 3],
    /// Editable body font family list.
    body_font_input: Entity<SingleLineInput>,
    /// Editable code font family list.
    code_font_input: Entity<SingleLineInput>,
    /// Editable application UI font family list.
    ui_font_input: Entity<SingleLineInput>,
    /// Editable PicGo Server URL.
    picgo_server_input: Entity<SingleLineInput>,
    tab_handles: std::collections::HashMap<String, FocusHandle>,
    /// Last painted window-space bounds of each tab target, keyed by tab key,
    /// plus the scroll region that owns the target. Cleared every render so
    /// only targets on the visible page take part in directional focus
    /// movement and reveal.
    tab_stops: Rc<RefCell<std::collections::HashMap<String, TabStop>>>,
    /// Last painted window-space bounds of each preference row's label and
    /// control children, keyed by the row's stable debug selector.
    preference_row_children: Rc<
        RefCell<std::collections::HashMap<String, PreferenceRowChildren>>,
    >,
    /// Region whose container is being built right now. `tab_frame` records
    /// it on each tab stop so `reveal_tab` can find the scroller handle from
    /// the stop instead of consulting `self.nav`.
    active_scroll_region: Rc<RefCell<Option<ScrollRegion>>>,
    /// Scroll handles for each page's scrolling container, keyed by the div id
    /// used in `render`. Created lazily on first `track_scroll` so the focused
    /// tab can be scrolled into view after a click or arrow-key move.
    page_scroll_handles: Rc<RefCell<std::collections::HashMap<&'static str, ScrollHandle>>>,
    /// Last painted window-space bounds of the category list, used as the
    /// spatial origin when Right moves focus from the list into the page.
    nav_list_bounds: Rc<RefCell<Option<Bounds<Pixels>>>>,
    /// Sets a config root for tests; production always leaves this None.
    config_dirs_override: Option<VelotypeConfigDirs>,
}

/// Arrow direction used for spatial focus movement between preference widgets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FocusDirection {
    Left,
    Right,
    Up,
    Down,
}

impl FocusDirection {
    /// Maps a keystroke key name to a focus direction.
    fn from_key(key: &str) -> Option<Self> {
        match key {
            "left" => Some(Self::Left),
            "right" => Some(Self::Right),
            "up" => Some(Self::Up),
            "down" => Some(Self::Down),
            _ => None,
        }
    }

    /// Ranks `to` as a destination from `from`, returning `None` when it does
    /// not lie in this direction. Targets sharing a band with the current one on
    /// the perpendicular axis win outright (that is how a grid advances row by
    /// row); travel along the axis of movement then dominates, and sideways
    /// offset only breaks ties between equally near targets.
    fn rank(self, from: Bounds<Pixels>, to: Bounds<Pixels>) -> Option<(bool, f32)> {
        let from_center = from.center();
        let to_center = to.center();
        let dx = to_center.x.as_f32() - from_center.x.as_f32();
        let dy = to_center.y.as_f32() - from_center.y.as_f32();
        let (travel, offset, aligned) = match self {
            Self::Left => (
                -dx,
                dy.abs(),
                Self::bands_overlap(
                    from.origin.y,
                    from.size.height,
                    to.origin.y,
                    to.size.height,
                ),
            ),
            Self::Right => (
                dx,
                dy.abs(),
                Self::bands_overlap(
                    from.origin.y,
                    from.size.height,
                    to.origin.y,
                    to.size.height,
                ),
            ),
            Self::Up => (
                -dy,
                dx.abs(),
                Self::bands_overlap(
                    from.origin.x,
                    from.size.width,
                    to.origin.x,
                    to.size.width,
                ),
            ),
            Self::Down => (
                dy,
                dx.abs(),
                Self::bands_overlap(
                    from.origin.x,
                    from.size.width,
                    to.origin.x,
                    to.size.width,
                ),
            ),
        };
        (travel > 0.5).then_some((!aligned, travel + 2.0 * offset))
    }

    fn bands_overlap(start: Pixels, length: Pixels, other_start: Pixels, other_length: Pixels) -> bool {
        let end = start.as_f32() + length.as_f32();
        let other_end = other_start.as_f32() + other_length.as_f32();
        other_start.as_f32() < end && start.as_f32() < other_end
    }
}

/// File association is an immediate OS action, not a persisted application preference.
#[derive(Debug, PartialEq, Eq)]
enum FileAssociationStatus {
    Checking,
    Associating,
    Associated,
    NotAssociated,
    NeedsConfirmation,
    Failed(String),
}

impl FileAssociationStatus {
    fn can_associate(&self) -> bool {
        matches!(
            self,
            Self::NotAssociated | Self::NeedsConfirmation | Self::Failed(_)
        )
    }
    fn is_busy(&self) -> bool {
        matches!(self, Self::Checking | Self::Associating)
    }
}

struct DropdownPlacement {
    left: f32,
    width: f32,
    above: bool,
    offset: f32,
    max_height: f32,
}

fn dropdown_panel_placement(
    trigger: Bounds<Pixels>,
    panel_height: f32,
    viewport_width: f32,
    viewport_height: f32,
    top_inset: f32,
) -> DropdownPlacement {
    let width = trigger.size.width.as_f32().clamp(
        DROPDOWN_PANEL_MIN_WIDTH,
        viewport_width - 2.0 * DROPDOWN_PANEL_MARGIN,
    );
    let left = trigger.origin.x.as_f32().clamp(
        DROPDOWN_PANEL_MARGIN,
        viewport_width - width - DROPDOWN_PANEL_MARGIN,
    );

    let trigger_bottom = trigger.origin.y.as_f32() + trigger.size.height.as_f32();
    let space_below =
        viewport_height - DROPDOWN_PANEL_MARGIN - (trigger_bottom + DROPDOWN_PANEL_GAP);
    let space_above = trigger.origin.y.as_f32() - DROPDOWN_PANEL_GAP - top_inset;

    let (above, offset, max_height) = if space_below >= panel_height {
        (false, trigger_bottom + DROPDOWN_PANEL_GAP, space_below)
    } else if space_above >= panel_height {
        (true, trigger.origin.y.as_f32() - DROPDOWN_PANEL_GAP, space_above)
    } else if space_below >= space_above {
        (false, trigger_bottom + DROPDOWN_PANEL_GAP, space_below)
    } else {
        (true, trigger.origin.y.as_f32() - DROPDOWN_PANEL_GAP, space_above)
    };

    DropdownPlacement {
        left,
        width,
        above,
        offset,
        max_height: max_height.max(0.0),
    }
}

/// Computes the scroll offset that reveals `target` inside `viewport` with the
/// least vertical movement.
///
/// Gaps are measured in window space. A target at least as tall as the
/// viewport minus twice the margin is top-aligned to `viewport.top() + margin`,
/// which keeps tall rows like the font grid readable instead of ping-ponging
/// between the edges. Otherwise a target closer than `margin` to either edge
/// shifts the offset just enough to restore the margin, and a target already
/// inside both insets is returned unchanged. The returned y never exceeds
/// `px(0.0)`, so content is never scrolled above its top, and x always passes
/// through untouched.
fn reveal_scroll_offset(
    viewport: Bounds<Pixels>,
    target: Bounds<Pixels>,
    offset: Point<Pixels>,
    margin: Pixels,
) -> Point<Pixels> {
    let viewport_height = viewport.size.height.as_f32();
    let target_height = target.size.height.as_f32();
    let top_gap = target.origin.y.as_f32() - viewport.origin.y.as_f32();
    let bottom_gap =
        viewport.origin.y.as_f32() + viewport_height - (target.origin.y.as_f32() + target_height);
    let margin = margin.as_f32();

    if target_height >= viewport_height - 2.0 * margin {
        // Tall target: pin its top edge to the viewport's top margin.
        return Point {
            x: offset.x,
            y: px((offset.y.as_f32() + margin - top_gap).min(0.0)),
        };
    }
    if top_gap < margin {
        // Target sits above the top inset: scroll up by the deficit.
        return Point {
            x: offset.x,
            y: px((offset.y.as_f32() + margin - top_gap).min(0.0)),
        };
    }
    if bottom_gap < margin {
        // Target sits below the bottom inset: scroll down by the deficit.
        return Point {
            x: offset.x,
            y: px((offset.y.as_f32() - (margin - bottom_gap)).min(0.0)),
        };
    }
    offset
}

/// Maps a page to the id of its scrollable container. The id is the same
/// string `ScrollRegion::id` returns and the page builder passes to
/// `page_scroll_handle`, so `reveal_tab` can never drift from the rendered
/// scrollers. Every nav variant has a scroller, even when its content never
/// overflows.
#[cfg(test)]
fn page_scroll_id(nav: PreferencesNav) -> &'static str {
    ScrollRegion::Page(nav).id()
}

/// High-contrast keyboard focus ring colour for the given background fill.
///
/// The ring has to read as an indicator, not as part of the widget edge, so it
/// flips polarity with the fill: a saturated deep blue over light fills and a
/// bright amber over dark or saturated fills.
fn focus_ring_color(background: Hsla) -> Hsla {
    let rgb = background.to_rgb();
    let luma = 0.2126 * rgb.r + 0.7152 * rgb.g + 0.0722 * rgb.b;
    if luma > 0.6 {
        Hsla::from(rgba(0x1d4ed8ff))
    } else {
        Hsla::from(rgba(0xfbbf24ff))
    }
}

/// Border colour for a category navigation item.
fn nav_border_color(theme: &Theme, selected: bool, list_focused: bool) -> Hsla {
    if selected && list_focused {
        focus_ring_color(theme.colors.dialog_primary_button_bg)
    } else {
        Hsla::transparent_black()
    }
}

/// Glyph painted by a shortcut chip's remove control. Matches the close glyph
/// the find bar uses, so every dismiss/remove control reads the same.
fn shortcut_remove_glyph() -> &'static str {
    "\u{00D7}"
}

/// Tab-stop key for one shortcut chip's remove control.
fn shortcut_remove_tab_key(index: usize, key_index: usize) -> String {
    format!("prefs-tab-shortcut-{index}-remove-{key_index}")
}

/// Highest number of remove controls registered per shortcut row.
///
/// A user can keep appending keystrokes, so the registry is sized past the
/// longest platform default list. Remove controls past the final bound still
/// render and still remove their keystroke; they only lose their keyboard tab
/// stop and focus ring.
fn shortcut_remove_tab_limit() -> usize {
    16
}

/// Tab-stop keys for one row's chip remove controls, in key order.
fn shortcut_remove_tab_keys(index: usize) -> Vec<String> {
    (0..shortcut_remove_tab_limit())
        .map(|key_index| shortcut_remove_tab_key(index, key_index))
        .collect()
}

/// True when a tab-stop key belongs to a chip's remove control.
///
/// Remove controls only exist while their chip is hovered, so they stay out of
/// the Tab order and arrow navigation; their ids still resolve for dispatch.
fn is_shortcut_remove_tab_key(key: &str) -> bool {
    key.starts_with("prefs-tab-shortcut-") && key.contains("-remove-")
}

/// True when the keystroke is the platform save shortcut: cmd+s on macOS,
/// ctrl+s elsewhere. Shift, alt, and function modifiers disqualify it.
fn is_save_shortcut(key: &Keystroke) -> bool {
    let m = key.modifiers;
    if m.alt || m.shift || m.function {
        return false;
    }
    let expected = if cfg!(target_os = "macos") {
        m.platform && !m.control
    } else {
        m.control && !m.platform
    };
    expected && key.key.eq_ignore_ascii_case("s")
}

#[derive(Clone, Copy)]
enum ImageRowControlKind {
    PasteDropdown,
    PicgoUrl,
    Switch,
}

impl PreferencesWindow {
    /// Builds the draft, saved baselines, and subscribed font inputs from preferences.
    fn new(
        preferences: AppPreferences,
        theme_options: Vec<ThemeCatalogEntry>,
        cx: &mut Context<Self>,
    ) -> Self {
        let selected_theme_id = if theme_options
            .iter()
            .any(|entry| entry.id == preferences.default_theme_id)
        {
            preferences.default_theme_id
        } else {
            DEFAULT_THEME_ID.into()
        };
        let startup_open = preferences.startup_open;
        let foreground_on_launch = preferences.foreground_on_launch;
        let single_instance = preferences.single_instance;
        let image_paste_behavior = preferences.image_paste_behavior;
        let image_paste_fallback = if image_paste_behavior == ImagePasteBehavior::UsePicGo {
            preferences.image_paste_fallback.local_only()
        } else {
            image_paste_behavior
        };
        let picgo_server_url = preferences.picgo_server_url.clone();
        let keybindings = preferences.keybindings;
        let fonts = preferences.fonts.clone();
        let font_catalog = FontCatalog::current(cx);
        let font_uses_system_default = font_uses_system_default(&fonts, &font_catalog);
        let body_font_input = cx.new(|cx| {
            SingleLineInput::new(fonts.body_stack.clone(), "e.g. .SystemUIFont", cx)
                .with_overflow(SingleLineOverflow::Ellipsis)
        });
        let code_font_input = cx.new(|cx| {
            SingleLineInput::new(fonts.code_stack.clone(), "e.g. Consolas, monospace", cx)
                .with_overflow(SingleLineOverflow::Ellipsis)
        });
        let ui_font_input = cx.new(|cx| {
            SingleLineInput::new(fonts.ui_stack.clone(), "e.g. .SystemUIFont", cx)
                .with_overflow(SingleLineOverflow::Ellipsis)
        });
        let picgo_server_input = cx.new(|cx| {
            SingleLineInput::new(picgo_server_url.clone(), DEFAULT_PICGO_SERVER_URL, cx)
                .with_overflow(SingleLineOverflow::Ellipsis)
        });
        cx.subscribe(&picgo_server_input, |this, input, _: &InputChanged, cx| {
            this.picgo_server_url = input.read(cx).value().to_string();
            if this.image_paste_behavior == ImagePasteBehavior::UsePicGo {
                this.check_picgo_server(cx);
            }
            cx.notify();
        })
        .detach();
        cx.subscribe(&body_font_input, |this, input, _: &InputChanged, cx| {
            this.fonts.body_stack = input.read(cx).value().to_string();
            this.refresh_font_availability(0);
            cx.notify();
        })
        .detach();
        cx.subscribe(&code_font_input, |this, input, _: &InputChanged, cx| {
            this.fonts.code_stack = input.read(cx).value().to_string();
            this.refresh_font_availability(1);
            cx.notify();
        })
        .detach();
        cx.subscribe(&ui_font_input, |this, input, _: &InputChanged, cx| {
            this.fonts.ui_stack = input.read(cx).value().to_string();
            this.refresh_font_availability(2);
            cx.notify();
        })
        .detach();
        let mut tab_handles = std::collections::HashMap::new();
        for key in TAB_KEYS {
            tab_handles.insert(key.to_string(), cx.focus_handle().tab_stop(true));
        }
        for index in 0..crate::components::shortcut_definitions().len() {
            tab_handles.insert(
                format!("prefs-tab-shortcut-{index}-record"),
                cx.focus_handle().tab_stop(true),
            );
            tab_handles.insert(
                format!("prefs-tab-shortcut-{index}-reset"),
                cx.focus_handle().tab_stop(true),
            );
            for key in shortcut_remove_tab_keys(index) {
                tab_handles.insert(key, cx.focus_handle().tab_stop(true));
            }
        }
        for (key, input) in [
            ("prefs-tab-font-body", &body_font_input),
            ("prefs-tab-font-code", &code_font_input),
            ("prefs-tab-font-ui", &ui_font_input),
        ] {
            if let Some(handle) = tab_handles.get_mut(key) {
                *handle = input.read(cx).focus_handle(cx).tab_stop(true);
            }
        }
        tab_handles.insert(
            "prefs-tab-image-picgo-url".to_string(),
            picgo_server_input.read(cx).focus_handle(cx).tab_stop(true),
        );
        Self {
            nav: PreferencesNav::Settings,
            startup_open,
            foreground_on_launch,
            single_instance,
            selected_theme_id: selected_theme_id.clone(),
            image_paste_behavior,
            image_paste_fallback,
            picgo_server_url: picgo_server_url.clone(),
            show_table_headers: preferences.show_table_headers,
            edit_tables_as_markdown: preferences.edit_tables_as_markdown,
            reveal_source_on_focus: preferences.reveal_source_on_focus,
            reveal_image_source_on_click: preferences.reveal_image_source_on_click,
            reveal_diagram_source_on_double_click: preferences
                .reveal_diagram_source_on_double_click,
            files_visible: preferences.workspace.files_visible,
            outline_visible: preferences.workspace.outline_visible,
            keybindings: keybindings.clone(),
            saved_startup_open: startup_open,
            saved_foreground_on_launch: foreground_on_launch,
            saved_single_instance: single_instance,
            saved_theme_id: selected_theme_id,
            saved_image_paste_behavior: image_paste_behavior,
            saved_image_paste_fallback: image_paste_fallback,
            saved_picgo_server_url: picgo_server_url,
            auto_download_updates: preferences.auto_download_updates,
            saved_auto_download_updates: preferences.auto_download_updates,
            file_associations: FileAssociationStatus::Checking,
            file_association_task: None,
            picgo_status: PicGoStatus::Checking,
            picgo_check_generation: 0,
            picgo_check_task: None,
            saved_show_table_headers: preferences.show_table_headers,
            saved_edit_tables_as_markdown: preferences.edit_tables_as_markdown,
            saved_reveal_source_on_focus: preferences.reveal_source_on_focus,
            saved_reveal_image_source_on_click: preferences.reveal_image_source_on_click,
            dropdown_highlight: 0,
            dropdown_trigger_bounds: Rc::new(
                RefCell::new([None; DROPDOWN_SLOT_COUNT]),
            ),
            dropdown_row_bounds: Rc::new(RefCell::new(Vec::new())),
            saved_reveal_diagram_source_on_double_click: preferences
                .reveal_diagram_source_on_double_click,
            saved_files_visible: preferences.workspace.files_visible,
            saved_outline_visible: preferences.workspace.outline_visible,
            saved_keybindings: keybindings,
            theme_options,
            focus_handle: cx.focus_handle(),
            startup_dropdown_open: false,
            foreground_dropdown_open: false,
            single_instance_dropdown_open: false,
            theme_dropdown_open: false,
            image_dropdown_open: false,
            recording_shortcut: None,
            shortcut_error: None,
            hovered_shortcut_chip: None,
            shortcut_chip_bounds: Rc::new(RefCell::new(std::collections::HashMap::new())),
            status_bar_enabled: preferences.status_bar.enabled,
            status_bar_show_word_count: preferences.status_bar.show_word_count,
            status_bar_show_cursor_position: preferences.status_bar.show_cursor_position,
            status_bar_show_sidebar_toggle: preferences.status_bar.show_sidebar_toggle,
            status_bar_show_mode_switch: preferences.status_bar.show_mode_switch,
            saved_status_bar_enabled: preferences.status_bar.enabled,
            saved_status_bar_show_word_count: preferences.status_bar.show_word_count,
            saved_status_bar_show_cursor_position: preferences.status_bar.show_cursor_position,
            saved_status_bar_show_sidebar_toggle: preferences.status_bar.show_sidebar_toggle,
            saved_status_bar_show_mode_switch: preferences.status_bar.show_mode_switch,
            fonts: fonts.clone(),
            saved_fonts: fonts,
            font_catalog,
            font_uses_system_default,
            body_font_input,
            code_font_input,
            ui_font_input,
            picgo_server_input,
            tab_handles,
            tab_stops: Rc::new(RefCell::new(std::collections::HashMap::new())),
            preference_row_children: Rc::new(RefCell::new(std::collections::HashMap::new())),
            active_scroll_region: Rc::new(RefCell::new(None)),
            page_scroll_handles: Rc::new(RefCell::new(std::collections::HashMap::new())),
            nav_list_bounds: Rc::new(RefCell::new(None)),
            config_dirs_override: None,
        }
    }

    fn tab_handle(&self, key: &str) -> Option<FocusHandle> {
        self.tab_handles.get(key).cloned()
    }

    /// Whether a tab stop was registered for `key`. Unregistered targets still
    /// render, they just carry no tab stop or focus ring.
    fn has_tab_handle(&self, key: &str) -> bool {
        self.tab_handles.contains_key(key)
    }

    /// Returns the scroll handle for the page container with the given div id,
    /// creating (and memoizing) one on first use.
    fn page_scroll_handle(&self, id: &'static str) -> ScrollHandle {
        self.page_scroll_handles
            .borrow_mut()
            .entry(id)
            .or_insert_with(ScrollHandle::new)
            .clone()
    }

    /// Builds the single scrolling container for the page that owns `region`.
    /// `region` becomes the active scroll region while `body` is built, so
    /// every `tab_frame` created inside it records the region on its tab stop;
    /// the previous active region is restored afterwards, so builders can
    /// nest or run in sequence without leaking state. The scroll styling is
    /// applied directly to the `Div` returned by `body`, so the page's rows
    /// stay the scroller's direct children: gpui measures `overflow_y_scroll`
    /// content height from direct laid-out children, and extra nesting makes
    /// every scroll offset clamp back to 0.
    fn scroll_region(
        &self,
        region: ScrollRegion,
        body: impl FnOnce(&Self) -> Div,
    ) -> impl IntoElement {
        let previous = self.active_scroll_region.borrow_mut().replace(region);
        let body = body(self);
        *self.active_scroll_region.borrow_mut() = previous;
        self.scroll_container(region, body)
            .w_full()
            .flex_1()
            .min_h(px(0.0))
            .min_w(px(0.0))
            .pr(px(IMAGE_PAGE_HORIZONTAL_CHROME))
    }

    /// Applies the shared scrolling-container styling: the region's stable id,
    /// vertical overflow scrolling, and the memoized scroll handle. Pages and
    /// the dropdown overlay both route through here so their div id, scroller,
    /// and reveal logic can never drift apart.
    ///
    fn scroll_container(&self, region: ScrollRegion, container: Div) -> gpui::Stateful<Div> {
        let selector = region.id();
        container
            .debug_selector(move || selector.to_string())
            .id(region.id())
            .overflow_y_scroll()
            .track_scroll(&self.page_scroll_handle(region.id()))
    }

    /// Scrolls the owning region's scroller so the tab target `key` comes
    /// into view. The scroll handle comes from the `ScrollRegion` recorded on
    /// the target's `TabStop` at build time, so reveal never consults
    /// `self.nav`; vertical scrolling is delegated to `reveal_scroll_offset`.
    /// A target that was never painted, has no recorded region, or whose
    /// center falls outside the scroller's horizontal span is a silent no-op.
    /// The offset is applied without clamping here: gpui re-clamps it during
    /// the next prepaint, so no timers or notifications are needed.
    fn reveal_tab(&self, key: &str) {
        let stop = self
            .tab_stops
            .borrow()
            .get(key)
            .copied()
            .filter(|stop| stop.bounds.size.width > px(0.0) && stop.bounds.size.height > px(0.0));
        let Some(stop) = stop else {
            return;
        };
        let Some(region) = stop.region else {
            return;
        };
        let target = stop.bounds;
        // Clone the handle out so the map borrow is dropped before set_offset.
        let Some(handle) = self.page_scroll_handles.borrow().get(region.id()).cloned() else {
            return;
        };
        let viewport = handle.bounds();
        if viewport.size.height <= px(0.0) {
            // The page has not been painted yet; nothing to scroll into view.
            return;
        }
        // Only vertical motion is owned here: a target whose center falls
        // outside the scroller's horizontal span is not ours to scroll.
        let center_x = target.center().x;
        if center_x < viewport.origin.x || center_x > viewport.origin.x + viewport.size.width {
            return;
        }
        let next = reveal_scroll_offset(viewport, target, handle.offset(), px(24.0));
        if next != handle.offset() {
            handle.set_offset(next);
        }
    }

    /// Scrolls the dropdown overlay's scroller so the highlighted row comes
    /// into view, using the row bounds recorded by the overlay list's prepaint
    /// hook and the insets math in `reveal_scroll_offset`. A missing handle,
    /// an unpainted overlay, or a zero-size row is a silent no-op.
    fn reveal_dropdown_row(&self) {
        let Some(row) = self
            .dropdown_row_bounds
            .borrow()
            .get(self.dropdown_highlight)
            .copied()
        else {
            return;
        };
        if row.size.width <= px(0.0) || row.size.height <= px(0.0) {
            return;
        }
        // Clone the handle out so the map borrow is dropped before set_offset.
        let Some(handle) = self
            .page_scroll_handles
            .borrow()
            .get(ScrollRegion::Dropdown.id())
            .cloned()
        else {
            return;
        };
        let viewport = handle.bounds();
        if viewport.size.height <= px(0.0) {
            // The overlay has not been painted yet; nothing to scroll into view.
            return;
        }
        let next = reveal_scroll_offset(viewport, row, handle.offset(), px(4.0));
        if next != handle.offset() {
            handle.set_offset(next);
        }
    }

    /// Tab key of the widget that currently holds keyboard focus, if any.
    fn focused_tab_key(&self, window: &Window) -> Option<String> {
        self.tab_handles
            .iter()
            .find(|(_, handle)| handle.is_focused(window))
            .map(|(key, _)| key.clone())
    }

    /// Visible tab targets in render order, used as a deterministic fallback
    /// when bounds alone cannot pick a destination.
    fn ordered_tab_keys(&self) -> Vec<String> {
        let mut keys: Vec<String> = TAB_KEYS.iter().map(|key| key.to_string()).collect();
        if self.image_paste_behavior == ImagePasteBehavior::UsePicGo {
            // The PicGo URL input renders ahead of the paste-action dropdown on
            // the image page, so its stop belongs there in render order.
            let key = "prefs-tab-image-picgo-url".to_string();
            match keys
                .iter()
                .position(|existing| existing == "prefs-tab-image-paste-action")
            {
                Some(pos) => keys.insert(pos, key),
                None => keys.push(key),
            }
        }
        keys.extend(
            (0..shortcut_definitions().len()).flat_map(|index| {
                [
                    format!("prefs-tab-shortcut-{index}-record"),
                    format!("prefs-tab-shortcut-{index}-reset"),
                ]
            }),
        );
        keys
    }

    /// Moves keyboard focus sequentially through the registered tab stops, in
    /// render order. Forward movement wraps at the last stop; backward
    /// movement from the page's first stop releases focus back to the category
    /// list instead of wrapping, so every page can always be exited with Tab
    /// and shift-Tab. `forward` false retreats. Only stops
    /// that are both registered (`tab_handles`) and currently painted
    /// (`tab_stops`) are traversed, so a page only visits its own widgets and
    /// every destination has recorded bounds for `reveal_tab`. With no focused
    /// stop, forward starts at the first key and backward at the last.
    fn move_tab_sequential(
        &mut self,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let stops = self.tab_stops.borrow();
        let keys: Vec<String> = self
            .ordered_tab_keys()
            .into_iter()
            .filter(|key| stops.contains_key(key) && self.tab_handles.contains_key(key))
            .collect();
        drop(stops);
        if keys.is_empty() {
            return false;
        }
        let next = match self
            .focused_tab_key(window)
            .as_deref()
            .and_then(|focused| keys.iter().position(|key| key == focused))
        {
            Some(pos) if forward => (pos + 1) % keys.len(),
            Some(0) => {
                // Backing off the page's first stop releases focus to the
                // category list instead of wrapping into the last stop, so
                // shift-Tab can always leave a page.
                self.focus_category_list(window, cx);
                return true;
            }
            Some(pos) => (pos + keys.len() - 1) % keys.len(),
            None if forward => 0,
            None => keys.len() - 1,
        };
        let key = keys[next].clone();
        let Some(handle) = self.tab_handle(&key) else {
            return false;
        };
        window.focus(&handle, cx);
        self.reveal_tab(&key);
        true
    }

    /// Moves focus to the nearest tab target in `direction`, reporting whether
    /// focus moved.
    fn move_tab_focus(
        &mut self,
        direction: FocusDirection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(current_key) = self.focused_tab_key(window) else {
            return false;
        };
        // Focus can land on a target whose bounds were never painted (the first
        // frame, or a widget from a page that is no longer on screen). Recover
        // to a visible target instead of letting the arrows go dead.
        let current = self.tab_stops.borrow().get(&current_key).map(|stop| stop.bounds);
        let Some(current) = current else {
            return self.recover_tab_focus(&current_key, direction, window, cx);
        };
        let destination = {
            let stops = self.tab_stops.borrow();
            let mut best: Option<((bool, f32), &str)> = None;
            for (key, stop) in stops.iter() {
                if key == &current_key || is_shortcut_remove_tab_key(key) {
                    continue;
                }
                let Some(rank) = direction.rank(current, stop.bounds) else {
                    continue;
                };
                let better = match best {
                    None => true,
                    Some((best_rank, _)) => {
                        rank.partial_cmp(&best_rank) == Some(std::cmp::Ordering::Less)
                    }
                };
                if better {
                    best = Some((rank, key.as_str()));
                }
            }
            best.map(|(_, key)| key.to_string())
        };
        let Some(destination) = destination else {
            return false;
        };
        let Some(handle) = self.tab_handle(&destination) else {
            return false;
        };
        window.focus(&handle, cx);
        self.reveal_tab(&destination);
        cx.notify();
        true
    }

    /// Moves focus from the category list into the pane. The destination is
    /// the tab stop on the active page whose recorded bounds sit nearest the
    /// category list spatially (minimum `FocusDirection::Right` rank), not
    /// simply the first key in the page's key list. Stops without recorded
    /// bounds are skipped, and the target is revealed through its recorded
    /// scroll region exactly like `move_tab_focus`.
    fn focus_nearest_tab_target(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(origin) = *self.nav_list_bounds.borrow() else {
            return false;
        };
        let active = ScrollRegion::Page(self.nav);
        let destination = {
            let stops = self.tab_stops.borrow();
            let mut best: Option<((bool, f32), &str)> = None;
            for (key, stop) in stops.iter() {
                if stop.region != Some(active) {
                    continue;
                }
                if is_shortcut_remove_tab_key(key) {
                    continue;
                }
                if stop.bounds.size.width <= px(0.0) || stop.bounds.size.height <= px(0.0) {
                    continue;
                }
                let Some(rank) = FocusDirection::Right.rank(origin, stop.bounds) else {
                    continue;
                };
                let better = match best {
                    None => true,
                    Some((best_rank, _)) => {
                        rank.partial_cmp(&best_rank) == Some(std::cmp::Ordering::Less)
                    }
                };
                if better {
                    best = Some((rank, key.as_str()));
                }
            }
            best.map(|(_, key)| key.to_string())
        };
        let Some(destination) = destination else {
            return false;
        };
        let Some(handle) = self.tab_handle(&destination) else {
            return false;
        };
        window.focus(&handle, cx);
        self.reveal_tab(&destination);
        cx.notify();
        true
    }

    /// Returns focus to the category list so up/down change categories again.
    fn focus_category_list(&self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    /// Moves focus off a target whose bounds were never painted and onto the
    /// first visible tab target, so arrow navigation keeps working.
    fn recover_tab_focus(
        &self,
        current: &str,
        direction: FocusDirection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let stops = self.tab_stops.borrow();
        let keys = self.ordered_tab_keys();
        let Some(current_idx) = keys.iter().position(|k| k == current) else {
            return false;
        };

        let key = match direction {
            FocusDirection::Right | FocusDirection::Down => {
                keys.iter()
                    .skip(current_idx + 1)
                    .find(|&k| stops.contains_key(k))
            }
            FocusDirection::Left | FocusDirection::Up => {
                keys.iter()
                    .take(current_idx)
                    .rev()
                    .find(|&k| stops.contains_key(k))
            }
        };

        // No visible target in the pressed direction (for example a left press
        // from the first key). Rather than leaving focus on an unpainted target,
        // fall back to any other painted target so the arrows keep working.
        let key = key.or_else(|| {
            keys.iter()
                .find(|k| k.as_str() != current && stops.contains_key(k.as_str()))
        });
        let Some(key) = key else {
            return false;
        };
        drop(stops);
        let Some(handle) = self.tab_handle(key) else {
            return false;
        };
        window.focus(&handle, cx);
        self.reveal_tab(key);
        cx.notify();
        true
    }

    fn tab_frame(
        &self,
        key: &str,
        window: &Window,
        theme: &Theme,
        track_focus: bool,
        content: impl IntoElement,
    ) -> Div {
        let handle = self.tab_handle(key);
        let focused = handle
            .as_ref()
            .is_some_and(|handle| handle.is_focused(window));
        let mut wrapper = div()
            .id(key.to_string())
            .rounded(px(theme.dimensions.menu_item_radius))
            .border(px(theme.dimensions.dialog_border_width))
            .border_color(if focused {
                focus_ring_color(theme.colors.dialog_surface)
            } else {
                Hsla::transparent_black()
            });
        if track_focus {
            if let Some(handle) = handle.as_ref() {
                wrapper = wrapper.track_focus(handle);
            }
        }
        let wrapper = wrapper.child(content);
        let bounds = self.tab_stops.clone();
        let region = self.active_scroll_region.borrow().clone();
        let bound_key = key.to_string();
        div()
            .child(wrapper)
            .on_children_prepainted(move |child_bounds, _window, _cx| {
                if let Some(child) = child_bounds.first() {
                    bounds.borrow_mut().insert(
                        bound_key.clone(),
                        TabStop {
                            bounds: *child,
                            region,
                        },
                    );
                }
            })
    }

    fn tab_target(
        &self,
        key: &str,
        window: &Window,
        theme: &Theme,
        content: impl IntoElement,
    ) -> Div {
        self.tab_frame(key, window, theme, true, content)
    }

    /// Like tab_target, for rows whose child is already a focusable input.
    fn field_tab_target(
        &self,
        key: &str,
        window: &Window,
        theme: &Theme,
        content: impl IntoElement,
    ) -> Div {
        self.tab_frame(key, window, theme, false, content)
    }

    /// Moves keyboard focus to a tab stop after it was clicked.
    ///
    /// A tab stop can be unregistered even though its control still renders:
    /// a shortcut chip's remove control past `shortcut_remove_tab_limit()` has
    /// no focus handle, and a click on it must not focus anything (and must not
    /// block the removal the click triggers).
    fn focus_clicked_tab(&self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        match self.tab_handle(key) {
            Some(handle) => window.focus(&handle, cx),
            None => {}
        }
    }

    /// Returns the first localized font syntax error in body, code, UI order.
    fn font_validation_error(&self, strings: &I18nStrings) -> Option<String> {
        [
            (&strings.preferences_font_body, &self.fonts.body_stack),
            (&strings.preferences_font_code, &self.fonts.code_stack),
            (&strings.preferences_font_ui, &self.fonts.ui_stack),
        ]
        .into_iter()
        .find_map(|(label, value)| {
            crate::fonts::parse_font_stack(value).err().map(|error| {
                let message = match error {
                    FontStackParseError::Empty => &strings.preferences_font_error_empty,
                    FontStackParseError::UnterminatedQuote => {
                        &strings.preferences_font_error_unterminated_quote
                    }
                };
                format!("{label}: {message}")
            })
        })
    }

    /// Rechecks one indexed font stack; invalid syntax does not show an availability warning.
    fn refresh_font_availability(&mut self, index: usize) {
        let input = match index {
            0 => &self.fonts.body_stack,
            1 => &self.fonts.code_stack,
            2 => &self.fonts.ui_stack,
            _ => return,
        };
        self.font_uses_system_default[index] = FontSettings::stack_uses_system_default(
            input,
            &self.font_catalog,
            std::env::consts::OS,
        )
        .unwrap_or(false);
    }

    /// Looks up the draft theme's display name, falling back to `Velotype`.
    fn selected_theme_name(&self) -> String {
        self.theme_options
            .iter()
            .find(|entry| entry.id == self.selected_theme_id)
            .map(|entry| entry.name.clone())
            .unwrap_or_else(|| "Velotype".into())
    }

    /// Compares draft values with saved baselines, normalizing shortcut overrides.
    fn has_unsaved_changes(&self) -> bool {
        self.startup_open != self.saved_startup_open
            || self.foreground_on_launch != self.saved_foreground_on_launch
            || self.single_instance != self.saved_single_instance
            || self.selected_theme_id != self.saved_theme_id
            || self.image_paste_behavior != self.saved_image_paste_behavior
            || self.image_paste_fallback != self.saved_image_paste_fallback
            || self.picgo_server_url != self.saved_picgo_server_url
            || self.auto_download_updates != self.saved_auto_download_updates
            || self.show_table_headers != self.saved_show_table_headers
            || self.edit_tables_as_markdown != self.saved_edit_tables_as_markdown
            || self.reveal_source_on_focus != self.saved_reveal_source_on_focus
            || self.reveal_image_source_on_click != self.saved_reveal_image_source_on_click
            || self.reveal_diagram_source_on_double_click
                != self.saved_reveal_diagram_source_on_double_click
            || self.files_visible != self.saved_files_visible
            || self.outline_visible != self.saved_outline_visible
            || normalize_shortcut_config(&self.keybindings)
                != normalize_shortcut_config(&self.saved_keybindings)
            || self.status_bar_enabled != self.saved_status_bar_enabled
            || self.status_bar_show_word_count != self.saved_status_bar_show_word_count
            || self.status_bar_show_cursor_position != self.saved_status_bar_show_cursor_position
            || self.status_bar_show_sidebar_toggle != self.saved_status_bar_show_sidebar_toggle
            || self.status_bar_show_mode_switch != self.saved_status_bar_show_mode_switch
            || self.fonts != self.saved_fonts
    }

    /// Returns true while any preferences dropdown list is expanded.
    fn any_dropdown_open(&self) -> bool {
        self.startup_dropdown_open
            || self.foreground_dropdown_open
            || self.single_instance_dropdown_open
            || self.theme_dropdown_open
            || self.image_dropdown_open
    }

    fn dropdown_slot_open(&self, slot: DropdownSlot) -> bool {
        match slot {
            DropdownSlot::Startup => self.startup_dropdown_open,
            DropdownSlot::Foreground => self.foreground_dropdown_open,
            DropdownSlot::SingleInstance => self.single_instance_dropdown_open,
            DropdownSlot::Theme => self.theme_dropdown_open,
            DropdownSlot::Image => self.image_dropdown_open,
        }
    }

    /// Dismisses every dropdown list and cancels shortcut recording.
    fn close_popups(&mut self) {
        self.startup_dropdown_open = false;
        self.foreground_dropdown_open = false;
        self.single_instance_dropdown_open = false;
        self.theme_dropdown_open = false;
        self.image_dropdown_open = false;
        self.recording_shortcut = None;
    }

    /// Category cycle used by Up/Down navigation.
    fn nav_order() -> [PreferencesNav; 8] {
        [
            PreferencesNav::Settings,
            PreferencesNav::File,
            PreferencesNav::Theme,
            PreferencesNav::Image,
            PreferencesNav::Editor,
            PreferencesNav::Sidebar,
            PreferencesNav::Shortcuts,
            PreferencesNav::StatusBar,
        ]
    }

    /// Runs the keyboard action for the tab target that currently holds focus.
    fn activate_focused(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(key) = self.focused_tab_key(window) else {
            return false;
        };
        let click = ClickEvent::default();
        if let Some(rest) = key.strip_prefix("prefs-tab-shortcut-") {
            if let Some((index_str, action)) = rest.rsplit_once('-') {
                if let Ok(index) = index_str.parse::<usize>() {
                    if let Some(definition) = Self::ordered_shortcut_definitions().get(index) {
                        let command = definition.command;
                        match action {
                            "record" => {
                                self.begin_recording_shortcut(command, &click, window, cx);
                                return true;
                            }
                            "reset" => {
                                self.reset_shortcut(command, &click, window, cx);
                                return true;
                            }
                            _ => {}
                        }
                    }
                } else if let Some((index_str, key_index_str)) = index_str.rsplit_once("-remove-") {
                    if let (Ok(index), Ok(key_index)) = (
                        index_str.parse::<usize>(),
                        key_index_str.parse::<usize>(),
                    ) {
                        if let Some(definition) = Self::ordered_shortcut_definitions().get(index) {
                            let command = definition.command;
                            if self.remove_shortcut_key_at(command, key_index, window, cx) {
                                return true;
                            }
                        }
                    }
                    return false;
                }
            }
            return false;
        }
        match key.as_str() {
            "prefs-tab-auto-updates" => {
                self.toggle_auto_download_updates(window, cx)
            },
            "prefs-tab-associate" => self.associate_file_formats(&click, window, cx),
            "prefs-tab-startup-open" => self.toggle_startup_dropdown(&click, window, cx),
            "prefs-tab-foreground" => self.toggle_foreground_dropdown(&click, window, cx),
            "prefs-tab-single-instance" => self.toggle_single_instance_dropdown(&click, window, cx),
            "prefs-tab-theme" => self.toggle_theme_dropdown(&click, window, cx),
            "prefs-tab-image-paste-action" => self.toggle_image_dropdown(&click, window, cx),
            "prefs-tab-image-reveal-on-click" => {
                self.toggle_reveal_image_source_on_click(window, cx)
            }
            "prefs-tab-image-reveal-diagram-source" => {
                self.toggle_reveal_diagram_source_on_double_click(window, cx)
            }
            "prefs-tab-editor-reveal-source-on-focus" => {
                self.toggle_reveal_source_on_focus(window, cx)
            }
            "prefs-tab-editor-show-table-headers" => {
                self.toggle_show_table_headers(window, cx)
            },
            "prefs-tab-editor-tables-as-markdown" => {
                self.toggle_edit_tables_as_markdown(window, cx)
            },
            "prefs-tab-statusbar-enabled" => self.toggle_status_bar_enabled(window, cx),
            "prefs-tab-statusbar-word-count" => self.toggle_status_bar_show_word_count(window, cx),
            "prefs-tab-statusbar-cursor-position" => {
                self.toggle_status_bar_show_cursor_position(window, cx)
            }
            "prefs-tab-statusbar-sidebar-toggle" => {
                self.toggle_status_bar_show_sidebar_toggle(window, cx)
            }
            "prefs-tab-statusbar-mode-switch" => {
                self.toggle_status_bar_show_mode_switch(window, cx)
            }
            _ => return false,
        }
        true
    }

    fn toggle_auto_download_updates(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.auto_download_updates = !self.auto_download_updates;
        cx.notify();
    }

    fn toggle_reveal_image_source_on_click(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.reveal_image_source_on_click = !self.reveal_image_source_on_click;
        cx.notify();
    }

    fn toggle_reveal_diagram_source_on_double_click(
        &mut self,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.reveal_diagram_source_on_double_click = !self.reveal_diagram_source_on_double_click;
        cx.notify();
    }

    fn toggle_reveal_source_on_focus(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.reveal_source_on_focus = !self.reveal_source_on_focus;
        cx.notify();
    }

    fn toggle_show_table_headers(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.show_table_headers = !self.show_table_headers;
        cx.notify();
    }

    fn toggle_files_visible(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.files_visible = !self.files_visible;
        cx.notify();
    }

    fn toggle_outline_visible(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.outline_visible = !self.outline_visible;
        cx.notify();
    }

    fn toggle_edit_tables_as_markdown(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.edit_tables_as_markdown = !self.edit_tables_as_markdown;
        cx.notify();
    }

    fn toggle_status_bar_enabled(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.status_bar_enabled = !self.status_bar_enabled;
        cx.notify();
    }

    fn toggle_status_bar_show_word_count(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.status_bar_show_word_count = !self.status_bar_show_word_count;
        cx.notify();
    }

    fn toggle_status_bar_show_cursor_position(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.status_bar_show_cursor_position = !self.status_bar_show_cursor_position;
        cx.notify();
    }

    fn toggle_status_bar_show_sidebar_toggle(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.status_bar_show_sidebar_toggle = !self.status_bar_show_sidebar_toggle;
        cx.notify();
    }

    fn toggle_status_bar_show_mode_switch(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.status_bar_show_mode_switch = !self.status_bar_show_mode_switch;
        cx.notify();
    }

    /// Moves the selected category by delta, wrapping at both ends.
    fn move_nav(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let order = Self::nav_order();
        let idx = order
            .iter()
            .position(|&n| n == self.nav)
            .expect("current nav missing from order");
        let next_idx = (idx as isize + delta).rem_euclid(order.len() as isize) as usize;
        self.enter_nav(order[next_idx], window, cx);
    }

    /// Centralized entry point for navigation that handles side effects and focus.
    fn enter_nav(&mut self, nav: PreferencesNav, window: &mut Window, cx: &mut Context<Self>) {
        self.nav = nav;
        self.close_popups();
        self.shortcut_error = None;
        if nav == PreferencesNav::Image
            && self.image_paste_behavior == ImagePasteBehavior::UsePicGo
        {
            self.check_picgo_server(cx);
        }
        cx.notify();
        window.focus(&self.focus_handle, cx);
    }

    /// Returns the length of the currently open dropdown.
    fn open_dropdown_len(&self) -> usize {
        if self.startup_dropdown_open {
            2
        } else if self.foreground_dropdown_open {
            2
        } else if self.single_instance_dropdown_open {
            2
        } else if self.theme_dropdown_open {
            self.theme_options.len()
        } else if self.image_dropdown_open {
            IMAGE_PASTE_OPTIONS.len()
        } else {
            0
        }
    }

    /// Returns the index of the current selection in the open dropdown.
    fn open_dropdown_selected(&self) -> usize {
        if self.startup_dropdown_open {
            if self.startup_open == StartupOpenPreference::NewFile { 0 } else { 1 }
        } else if self.foreground_dropdown_open {
            if self.foreground_on_launch { 0 } else { 1 }
        } else if self.single_instance_dropdown_open {
            if self.single_instance { 0 } else { 1 }
        } else if self.theme_dropdown_open {
            self.theme_options
                .iter()
                .position(|t| t.id == self.selected_theme_id)
                .unwrap_or(0)
        } else if self.image_dropdown_open {
            IMAGE_PASTE_OPTIONS
                .iter()
                .position(|&b| b == self.image_paste_behavior)
                .unwrap_or(0)
        } else {
            0
        }
    }

    /// Resets the dropdown highlight to the current selection.
    fn reset_dropdown_highlight(&mut self) {
        self.dropdown_highlight = self.open_dropdown_selected();
    }

    /// Moves the dropdown highlight with wrapping.
    fn move_dropdown_highlight(&mut self, delta: isize) {
        let len = self.open_dropdown_len();
        if len == 0 {
            return;
        }
        self.dropdown_highlight = (self.dropdown_highlight as isize + delta)
            .rem_euclid(len as isize) as usize;
    }

    /// Commits the highlighted item and closes the dropdown.
    fn commit_dropdown_highlight(&mut self, cx: &mut Context<Self>) {
        let idx = self.dropdown_highlight;
        if self.startup_dropdown_open {
            if idx == 0 {
                self.startup_open = StartupOpenPreference::NewFile;
            } else {
                self.startup_open = StartupOpenPreference::LastOpenedFile;
            }
            self.startup_dropdown_open = false;
            cx.notify();
        } else if self.foreground_dropdown_open {
            self.foreground_on_launch = idx == 0;
            self.foreground_dropdown_open = false;
            cx.notify();
        } else if self.single_instance_dropdown_open {
            self.single_instance = idx == 0;
            self.single_instance_dropdown_open = false;
            cx.notify();
        } else if self.theme_dropdown_open {
            if let Some(theme) = self.theme_options.get(idx) {
                self.selected_theme_id = theme.id.clone();
            }
            self.theme_dropdown_open = false;
            cx.notify();
        } else if self.image_dropdown_open {
            if let Some(&behavior) = IMAGE_PASTE_OPTIONS.get(idx) {
                if behavior != ImagePasteBehavior::UsePicGo {
                    self.image_paste_fallback = behavior;
                }
                self.image_paste_behavior = behavior;
                self.image_dropdown_open = false;
                if behavior == ImagePasteBehavior::UsePicGo {
                    self.check_picgo_server(cx);
                }
                cx.notify();
            }
        }
    }

    fn handle_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.recording_shortcut.is_some() {
            self.capture_shortcut_key(event, window, cx);
            return;
        }

        if self.any_dropdown_open() {
            if !event.keystroke.modifiers.modified() {
                match event.keystroke.key.as_str() {
                    "up" => {
                        self.move_dropdown_highlight(-1);
                        self.reveal_dropdown_row();
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                    "down" => {
                        self.move_dropdown_highlight(1);
                        self.reveal_dropdown_row();
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                    "enter" | "space" if !event.keystroke.modifiers.modified() => {
                        self.commit_dropdown_highlight(cx);
                        cx.stop_propagation();
                        return;
                    }
                    "escape" => {
                        self.close_popups();
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                    _ => {}
                }
            }
        }

        if is_save_shortcut(&event.keystroke) {
            cx.stop_propagation();
            self.save_draft(window, cx);
            return;
        }

        if event.keystroke.key.eq_ignore_ascii_case("escape")
            && !event.keystroke.modifiers.modified()
        {
            cx.stop_propagation();
            self.cancel_dialog(window);
            return;
        }

        if event.keystroke.key.as_str() == "tab" {
            if event.keystroke.modifiers.platform
                || event.keystroke.modifiers.control
                || event.keystroke.modifiers.alt
            {
                return;
            }
            if event.keystroke.modifiers.shift {
                self.move_tab_sequential(false, window, cx);
            } else {
                self.move_tab_sequential(true, window, cx);
            }
            cx.notify();
            cx.stop_propagation();
            return;
        }

        if matches!(event.keystroke.key.as_str(), "enter" | "space")
            && !event.keystroke.modifiers.modified()
        {
            if self.activate_focused(window, cx) {
                cx.stop_propagation();
            }
            return;
        }

        if event.keystroke.modifiers.modified() {
            return;
        }

        if self.any_dropdown_open() {
            return;
        }

        if let Some(direction) = FocusDirection::from_key(event.keystroke.key.as_str()) {
            if self.focused_tab_key(window).is_some() {
                let moved = self.move_tab_focus(direction, window, cx);
                if std::env::var("VELOTYPE_PREFS_KEY_TRACE").is_ok() {
                    eprintln!(
                        "[prefs-key-trace] arrow {direction:?} focused={:?} moved={moved} stops={}",
                        self.focused_tab_key(window),
                        self.tab_stops.borrow().len()
                    );
                }
                if !moved && direction == FocusDirection::Left {
                    self.focus_category_list(window, cx);
                }
                cx.stop_propagation();
                return;
            }
            if direction == FocusDirection::Right
                && self.focus_handle.is_focused(window)
                && self.focus_nearest_tab_target(window, cx)
            {
                cx.stop_propagation();
                return;
            }
        }

        match event.keystroke.key.as_str() {
            "up" => {
                self.move_nav(-1, window, cx);
                cx.stop_propagation();
                return;
            }
            "down" => {
                self.move_nav(1, window, cx);
                cx.stop_propagation();
                return;
            }
            _ => {}
        }

        self.capture_shortcut_key(event, window, cx);
    }

    fn set_nav_settings(&mut self, _: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.enter_nav(PreferencesNav::Settings, window, cx);
    }

    /// Serializes background checks/actions and refreshes after the system default-app UI returns.
    fn update_file_associations(
        &mut self,
        associate: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.file_associations.is_busy() && self.file_association_task.is_some() {
            return;
        }
        self.file_associations = if associate {
            FileAssociationStatus::Associating
        } else {
            FileAssociationStatus::Checking
        };
        let handle = window.window_handle();
        let task = cx.background_executor().spawn(async move {
            let settings = if associate {
                crate::file_associations::associate()?
            } else {
                None
            };
            // User confirmation comes before rechecking; a failed query must not block Settings.
            if settings.is_some() {
                return anyhow::Ok((false, settings));
            }
            let associated = crate::file_associations::is_associated()?;
            anyhow::ensure!(
                !associate || associated,
                "the system did not apply the Markdown file associations"
            );
            anyhow::Ok((associated, settings))
        });
        self.file_association_task = Some(cx.spawn(
            async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let result = task.await;
                let _ = cx.update_window(handle, |_, window, cx| {
                    let _ = this.update(cx, |this, cx| {
                        this.file_associations = match result {
                            Ok((true, _)) => FileAssociationStatus::Associated,
                            Ok((false, Some(url))) => {
                                cx.open_url(url);
                                FileAssociationStatus::NeedsConfirmation
                            }
                            Ok((false, None)) => FileAssociationStatus::NotAssociated,
                            Err(error) => {
                                let strings = cx.global::<I18nManager>().strings_arc();
                                let message = strings
                                    .preferences_file_associations_failed
                                    .replace("{error}", &format!("{error:#}"));
                                if associate {
                                    let _ = window.prompt(
                                        PromptLevel::Critical,
                                        &strings.preferences_file_associations,
                                        Some(&message),
                                        &[strings.info_dialog_ok.as_str()],
                                        cx,
                                    );
                                }
                                FileAssociationStatus::Failed(message)
                            }
                        };
                        cx.notify();
                    });
                });
            },
        ));
        cx.notify();
    }

    /// Leaves already-associated and in-flight states inert even if invoked outside the button.
    fn associate_file_formats(
        &mut self,
        _: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.file_associations.can_associate() {
            self.update_file_associations(true, window, cx);
        }
    }

    /// Shows startup settings and closes dropdowns and shortcut recording.
    fn set_nav_file(&mut self, _: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.enter_nav(PreferencesNav::File, window, cx);
    }

    /// Shows theme/font settings and closes dropdowns and shortcut recording.
    fn set_nav_theme(&mut self, _: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.enter_nav(PreferencesNav::Theme, window, cx);
    }

    /// Shows image settings and closes dropdowns and shortcut recording.
    fn set_nav_image(&mut self, _: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.enter_nav(PreferencesNav::Image, window, cx);
    }

    /// Probes the configured loopback server without uploading clipboard data.
    fn check_picgo_server(&mut self, cx: &mut Context<Self>) {
        self.picgo_check_generation = self.picgo_check_generation.wrapping_add(1);
        let generation = self.picgo_check_generation;
        let url = self.picgo_server_url.clone();
        self.picgo_status = PicGoStatus::Checking;
        self.picgo_check_task = Some(cx.spawn(
            async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                cx.background_executor()
                    .timer(Duration::from_millis(300))
                    .await;
                let (sender, receiver) = oneshot::channel();
                thread::spawn(move || {
                    let result = crate::editor::picgo::probe_server(&url);
                    let _ = sender.send(result);
                });
                let result = receiver.await.unwrap_or(Ok(false));
                let _ = this.update(cx, |this, cx| {
                    if this.picgo_check_generation != generation {
                        return;
                    }
                    this.picgo_status = match result {
                        Ok(true) => PicGoStatus::Available,
                        Ok(false) => PicGoStatus::Legacy,
                        Err(_) => PicGoStatus::Unavailable,
                    };
                    cx.notify();
                });
            },
        ));
    }

    /// Shows shortcut settings, closes dropdowns, and clears the recording error.
    fn set_nav_editor(&mut self, _: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.enter_nav(PreferencesNav::Editor, window, cx);
    }

    fn set_nav_sidebar(&mut self, _: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.enter_nav(PreferencesNav::Sidebar, window, cx);
    }

    fn set_nav_shortcuts(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.nav = PreferencesNav::Shortcuts;
        self.startup_dropdown_open = false;
        self.foreground_dropdown_open = false;
        self.single_instance_dropdown_open = false;
        self.theme_dropdown_open = false;
        self.image_dropdown_open = false;
        self.shortcut_error = None;
        cx.notify();
    }

    /// Shows status bar settings and closes dropdowns and shortcut recording.
    fn set_nav_status_bar(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.nav = PreferencesNav::StatusBar;
        self.startup_dropdown_open = false;
        self.theme_dropdown_open = false;
        self.image_dropdown_open = false;
        self.recording_shortcut = None;
        cx.notify();
    }

    /// Toggles startup options and closes the other dropdowns.
    fn toggle_startup_dropdown(&mut self, _: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.startup_dropdown_open = !self.startup_dropdown_open;
        self.foreground_dropdown_open = false;
        self.single_instance_dropdown_open = false;
        self.theme_dropdown_open = false;
        self.image_dropdown_open = false;
        self.reset_dropdown_highlight();
        self.focus_clicked_tab("prefs-tab-startup-open", window, cx);
        cx.notify();
    }

    fn toggle_foreground_dropdown(
        &mut self,
        _: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.foreground_dropdown_open = !self.foreground_dropdown_open;
        self.startup_dropdown_open = false;
        self.single_instance_dropdown_open = false;
        self.theme_dropdown_open = false;
        self.image_dropdown_open = false;
        self.reset_dropdown_highlight();
        self.focus_clicked_tab("prefs-tab-foreground", window, cx);
        cx.notify();
    }

    fn toggle_single_instance_dropdown(
        &mut self,
        _: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.single_instance_dropdown_open = !self.single_instance_dropdown_open;
        self.startup_dropdown_open = false;
        self.foreground_dropdown_open = false;
        self.theme_dropdown_open = false;
        self.image_dropdown_open = false;
        self.reset_dropdown_highlight();
        self.focus_clicked_tab("prefs-tab-single-instance", window, cx);
        cx.notify();
    }

    /// Toggles theme options and closes the other dropdowns.
    fn toggle_theme_dropdown(&mut self, _: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.theme_dropdown_open = !self.theme_dropdown_open;
        self.startup_dropdown_open = false;
        self.foreground_dropdown_open = false;
        self.single_instance_dropdown_open = false;
        self.image_dropdown_open = false;
        self.reset_dropdown_highlight();
        self.focus_clicked_tab("prefs-tab-theme", window, cx);
        cx.notify();
    }

    /// Toggles image storage options and closes the other dropdowns.
    fn toggle_image_dropdown(&mut self, _: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.image_dropdown_open = !self.image_dropdown_open;
        self.startup_dropdown_open = false;
        self.foreground_dropdown_open = false;
        self.single_instance_dropdown_open = false;
        self.theme_dropdown_open = false;
        self.reset_dropdown_highlight();
        self.focus_clicked_tab("prefs-tab-image-paste-action", window, cx);
        cx.notify();
    }

    /// Closes the window without persisting the draft.
    fn cancel(&mut self, _: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_dialog(window);
        cx.notify();
    }

    /// Closes the window without persisting the draft; shared by the Cancel
    /// button, bare Escape, and the titlebar close button.
    fn cancel_dialog(&mut self, window: &mut Window) {
        window.remove_window();
    }

    /// Closes without saving when the custom titlebar receives a standard click.
    fn on_titlebar_close(
        &mut self,
        event: &ClickEvent,
        window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        if event.standard_click() {
            self.cancel_dialog(window);
        }
    }

    /// Saves the draft when the global SaveDocument action reaches this window.
    fn on_save_document(&mut self, _: &SaveDocument, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        self.save_draft(window, cx);
    }

    /// Click handler for the Save button; the work lives in `save_draft`.
    fn save(&mut self, _: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.save_draft(window, cx);
    }

    /// Validates and saves a changed draft, prompting on write failure before applying it.
    /// Shared by the Save button, the save shortcut, and the SaveDocument action;
    /// `config_dirs_override` is a test seam only.
    fn save_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.has_unsaved_changes() {
            return;
        }

        let strings = cx.global::<I18nManager>().strings();
        if self.font_validation_error(strings).is_some() {
            cx.notify();
            return;
        }

        let preferences = match save_preferences_from_view(
            self,
            self.config_dirs_override.as_ref(),
        ) {
            Ok(preferences) => preferences,
            Err(err) => {
                let strings = cx.global::<I18nManager>().strings().clone();
                let ok = strings.info_dialog_ok;
                let buttons = [ok.as_str()];
                let _ = window.prompt(
                    PromptLevel::Critical,
                    &strings.preferences_save_failed_title,
                    Some(&err.to_string()),
                    &buttons,
                    cx,
                );
                return;
            }
        };

        self.apply_saved_preferences(preferences, window, cx);
        window.remove_window();
    }

    /// Applies saved theme, shortcuts, bar flags, and fonts, then resets dirty baselines.
    /// Keeps this window open, active, and focused.
    fn apply_saved_preferences(
        &mut self,
        preferences: AppPreferences,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let theme_changed = cx.update_global::<ThemeManager, _>(|theme_manager, _cx| {
            theme_manager.set_theme_by_id(&preferences.default_theme_id)
        });
        if !theme_changed {
            let _ = cx.update_global::<ThemeManager, _>(|theme_manager, _cx| {
                theme_manager.set_theme_by_id(DEFAULT_THEME_ID)
            });
        }
        cx.clear_key_bindings();
        install_keybindings(cx, &preferences.keybindings);
        bind_preferences_keys(cx);
        crate::components::single_line_input::install_keybindings(cx);
        crate::app_menu::install_menus(cx);
        cx.update_global::<EditorSettings, _>(|settings, _cx| {
            settings.status_bar_settings.status_bar_enabled = preferences.status_bar.enabled;
            settings.status_bar_settings.status_bar_show_word_count =
                preferences.status_bar.show_word_count;
            settings.status_bar_settings.status_bar_show_cursor_position =
                preferences.status_bar.show_cursor_position;
            settings.status_bar_settings.status_bar_show_sidebar_toggle =
                preferences.status_bar.show_sidebar_toggle;
            settings.status_bar_settings.status_bar_show_mode_switch =
                preferences.status_bar.show_mode_switch;
            settings.show_table_headers = preferences.show_table_headers;
            settings.edit_tables_as_markdown = preferences.edit_tables_as_markdown;
            settings.reveal_source_on_focus = preferences.reveal_source_on_focus;
            settings.reveal_image_source_on_click = preferences.reveal_image_source_on_click;
            settings.reveal_diagram_source_on_double_click =
                preferences.reveal_diagram_source_on_double_click;
            // Only the visibility flags come from the preferences window; the
            // drawer and section flags stay as the editor last persisted them.
            settings.workspace.files_visible = preferences.workspace.files_visible;
            settings.workspace.outline_visible = preferences.workspace.outline_visible;
        });
        FontSettings::update(cx, preferences.fonts.clone())
            .expect("saved font stacks were validated");
        cx.refresh_windows();
        window.activate_window();
        self.focus_handle.focus(window, cx);
        self.saved_startup_open = self.startup_open;
        self.saved_foreground_on_launch = self.foreground_on_launch;
        self.saved_single_instance = self.single_instance;
        self.saved_theme_id = self.selected_theme_id.clone();
        self.saved_image_paste_behavior = self.image_paste_behavior;
        self.saved_image_paste_fallback = self.image_paste_fallback;
        self.saved_picgo_server_url = self.picgo_server_url.clone();
        self.saved_auto_download_updates = self.auto_download_updates;
        crate::updater::set_auto_download(cx, preferences.auto_download_updates);
        self.saved_keybindings = normalize_shortcut_config(&self.keybindings);
        self.saved_status_bar_enabled = self.status_bar_enabled;
        self.saved_status_bar_show_word_count = self.status_bar_show_word_count;
        self.saved_status_bar_show_cursor_position = self.status_bar_show_cursor_position;
        self.saved_status_bar_show_sidebar_toggle = self.status_bar_show_sidebar_toggle;
        self.saved_status_bar_show_mode_switch = self.status_bar_show_mode_switch;
        self.saved_fonts = self.fonts.clone();
        self.saved_show_table_headers = self.show_table_headers;
        self.saved_edit_tables_as_markdown = self.edit_tables_as_markdown;
        self.saved_reveal_source_on_focus = self.reveal_source_on_focus;
        self.saved_reveal_image_source_on_click = self.reveal_image_source_on_click;
        self.saved_reveal_diagram_source_on_double_click =
            self.reveal_diagram_source_on_double_click;
        self.saved_files_visible = self.files_visible;
        self.saved_outline_visible = self.outline_visible;
        cx.notify();
    }

    /// Builds a navigation button with selected-page styling and a click listener.
    fn nav_button(
        &self,
        id: &'static str,
        label: String,
        selected: bool,
        list_focused: bool,
        theme: &Theme,
        on_click: fn(&mut Self, &ClickEvent, &mut Window, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let c = &theme.colors;
        let d = &theme.dimensions;
        let t = &theme.typography;
        div()
            .h(px(34.0))
            .w(px(156.0))
            .px(px(12.0))
            .flex()
            .items_center()
            .justify_end()
            .rounded(px(d.menu_item_radius))
            .cursor_pointer()
            .text_size(px(t.dialog_body_size))
            .font_weight(t.dialog_button_weight.to_font_weight())
            .text_color(if selected {
                c.dialog_primary_button_text
            } else {
                c.dialog_body
            })
            .bg(if selected {
                c.dialog_primary_button_bg
            } else {
                c.dialog_secondary_button_bg
            })
            .hover(move |this| {
                this.bg(if selected {
                    c.dialog_primary_button_hover
                } else {
                    c.dialog_secondary_button_hover
                })
            })
            .border(px(d.dialog_border_width))
            .border_color(nav_border_color(theme, selected, list_focused))
            .shadow(if selected && list_focused {
                vec![BoxShadow {
                    color: nav_border_color(theme, selected, list_focused),
                    offset: point(px(0.0), px(0.0)),
                    blur_radius: px(0.0),
                    spread_radius: px(1.0),
                    inset: false,
                }]
            } else {
                Vec::new()
            })
            .id(id)
            .child(label)
            .on_click(cx.listener(on_click))
    }

    /// Builds the current-value button that opens a preferences dropdown.
    fn dropdown_button(
        id: &'static str,
        label: String,
        theme: &Theme,
        on_click: fn(&mut Self, &ClickEvent, &mut Window, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let c = &theme.colors;
        let d = &theme.dimensions;
        let t = &theme.typography;
        div()
            .w_full()
            .min_w(px(0.0))
            .min_h(px(36.0))
            .px(px(12.0))
            .flex()
            .items_center()
            .justify_between()
            .rounded(px(d.menu_item_radius))
            .border(px(d.dialog_border_width))
            .border_color(c.dialog_border)
            .bg(c.dialog_secondary_button_bg)
            .hover(|this| this.bg(c.dialog_secondary_button_hover))
            .cursor_pointer()
            .text_size(px(t.dialog_body_size))
            .text_color(c.dialog_body)
            .overflow_hidden()
            .id(id)
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .truncate()
                    .child(label),
            )
            .child(div().flex_shrink_0().pl(px(6.0)).child("v"))
            .on_click(cx.listener(on_click))
    }

    /// Builds a selectable dropdown row with current-selection highlighting.
    fn dropdown_item(
        id: impl Into<ElementId>,
        label: String,
        selected: bool,
        highlighted: bool,
        theme: &Theme,
        on_click: impl Fn(&mut Self, &ClickEvent, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let c = &theme.colors;
        let d = &theme.dimensions;
        let t = &theme.typography;
        div()
            .w_full()
            .min_w(px(0.0))
            .min_h(px(30.0))
            .px(px(12.0))
            .flex()
            .items_center()
            .rounded(px(d.menu_item_radius))
            .cursor_pointer()
            .border(px(if highlighted { d.dialog_border_width } else { 0.0 }))
            .border_color(c.dialog_border)
            .bg(if highlighted || selected {
                c.selection
            } else {
                c.dialog_surface
            })
            .hover(|this| this.bg(c.dialog_secondary_button_hover))
            .text_size(px(t.dialog_body_size))
            .text_color(c.dialog_body)
            .id(id)
            .child(label)
            .on_click(cx.listener(on_click))
    }

    fn track_dropdown_trigger(
        &self,
        slot: DropdownSlot,
        trigger: impl IntoElement,
        weak: WeakEntity<Self>,
    ) -> impl IntoElement {
        let bounds = self.dropdown_trigger_bounds.clone();
        div()
            .w_full()
            .min_w(px(0.0))
            .child(trigger)
            .on_children_prepainted(move |child_bounds, _window, cx| {
                let Some(child) = child_bounds.first() else {
                    return;
                };
                let mut bounds = bounds.borrow_mut();
                let index = slot.index();
                let changed = bounds[index] != Some(*child);
                bounds[index] = Some(*child);
                if changed {
                    let Some(entity) = weak.upgrade() else {
                        return;
                    };
                    entity.update(cx, |this, cx| {
                        if this.dropdown_slot_open(slot) {
                            cx.notify();
                            cx.refresh_windows();
                        }
                    });
                }
            })
    }

    fn render_dropdown_overlay(
        &self,
        theme: &Theme,
        strings: &crate::i18n::I18nStrings,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.any_dropdown_open() {
            return None;
        }
        let (slot, row_count, list) = self.open_dropdown_list(theme, strings, cx)?;
        let trigger = (*self.dropdown_trigger_bounds.borrow())[slot.index()]?;
        let c = &theme.colors;
        let d = &theme.dimensions;
        let viewport = window.viewport_size();
        let viewport_width = viewport.width.as_f32();
        let viewport_height = viewport.height.as_f32();
        let border = d.dialog_border_width;
        let rows = row_count as f32;
        let list_height = rows * DROPDOWN_ROW_HEIGHT + (rows - 1.0).max(0.0) * DROPDOWN_ROW_GAP;
        let panel_height = list_height + DROPDOWN_PANEL_PADDING * 2.0 + border * 2.0;

        let top_inset = custom_titlebar_height(window, d) + DROPDOWN_PANEL_MARGIN;
        let placement = dropdown_panel_placement(
            trigger,
            panel_height,
            viewport_width,
            viewport_height,
            top_inset,
        );

        let panel = div()
            .absolute()
            .left(px(placement.left))
            .w(px(placement.width))
            .max_h(px(placement.max_height))
            .p(px(DROPDOWN_PANEL_PADDING))
            .flex()
            .flex_col()
            .gap(px(DROPDOWN_ROW_GAP))
            .occlude()
            .bg(c.dialog_surface)
            .border(px(border))
            .border_color(c.dialog_border)
            .rounded(px(d.menu_panel_radius))
            .shadow_lg()
            .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                cx.stop_propagation()
            })
            .child(list);
        let mut panel = self.scroll_container(ScrollRegion::Dropdown, panel);

        if placement.above {
            panel = panel.bottom(px(viewport_height - placement.offset));
        } else {
            panel = panel.top(px(placement.offset));
        }
        Some(panel.into_any_element())
    }

    /// Builds the open dropdown's row list and records every row's painted
    /// bounds so `reveal_dropdown_row` can scroll the highlight into view.
    fn open_dropdown_list(
        &self,
        theme: &Theme,
        strings: &crate::i18n::I18nStrings,
        cx: &mut Context<Self>,
    ) -> Option<(DropdownSlot, usize, Div)> {
        let (slot, row_count, list) = self.build_dropdown_list(theme, strings, cx)?;
        let rows = self.dropdown_row_bounds.clone();
        let list = list.on_children_prepainted(move |child_bounds, _window, _cx| {
            let mut rows = rows.borrow_mut();
            rows.clear();
            rows.extend_from_slice(&child_bounds);
        });
        Some((slot, row_count, list))
    }

    fn build_dropdown_list(
        &self,
        theme: &Theme,
        strings: &crate::i18n::I18nStrings,
        cx: &mut Context<Self>,
    ) -> Option<(DropdownSlot, usize, Div)> {
        let mut list = div()
            .w_full()
            .min_w(px(0.0))
            .flex()
            .flex_col()
            .gap(px(DROPDOWN_ROW_GAP));
        if self.startup_dropdown_open {
            list = list
                .child(Self::dropdown_item(
                    "preferences-startup-new-file",
                    strings.preferences_startup_new_file.clone(),
                    self.startup_open == StartupOpenPreference::NewFile,
                    self.dropdown_highlight == 0,
                    theme,
                    |this, _, _, cx| {
                        this.startup_open = StartupOpenPreference::NewFile;
                        this.startup_dropdown_open = false;
                        cx.notify();
                    },
                    cx,
                ))
                .child(Self::dropdown_item(
                    "preferences-startup-last-opened-file",
                    strings.preferences_startup_last_opened_file.clone(),
                    self.startup_open == StartupOpenPreference::LastOpenedFile,
                    self.dropdown_highlight == 1,
                    theme,
                    |this, _, _, cx| {
                        this.startup_open = StartupOpenPreference::LastOpenedFile;
                        this.startup_dropdown_open = false;
                        cx.notify();
                    },
                    cx,
                ));
            return Some((DropdownSlot::Startup, 2, list));
        }
        if self.foreground_dropdown_open {
            list = list
                .child(Self::dropdown_item(
                    "preferences-foreground-enabled",
                    strings.preferences_foreground_enabled.clone(),
                    self.foreground_on_launch,
                    self.dropdown_highlight == 0,
                    theme,
                    |this, _, _, cx| {
                        this.foreground_on_launch = true;
                        this.foreground_dropdown_open = false;
                        cx.notify();
                    },
                    cx,
                ))
                .child(Self::dropdown_item(
                    "preferences-foreground-disabled",
                    strings.preferences_foreground_disabled.clone(),
                    !self.foreground_on_launch,
                    self.dropdown_highlight == 1,
                    theme,
                    |this, _, _, cx| {
                        this.foreground_on_launch = false;
                        this.foreground_dropdown_open = false;
                        cx.notify();
                    },
                    cx,
                ));
            return Some((DropdownSlot::Foreground, 2, list));
        }
        if self.single_instance_dropdown_open {
            list = list
                .child(Self::dropdown_item(
                    "preferences-single-instance-shared",
                    strings.preferences_single_instance_shared.clone(),
                    self.single_instance,
                    self.dropdown_highlight == 0,
                    theme,
                    |this, _, _, cx| {
                        this.single_instance = true;
                        this.single_instance_dropdown_open = false;
                        cx.notify();
                    },
                    cx,
                ))
                .child(Self::dropdown_item(
                    "preferences-single-instance-separate",
                    strings.preferences_single_instance_separate.clone(),
                    !self.single_instance,
                    self.dropdown_highlight == 1,
                    theme,
                    |this, _, _, cx| {
                        this.single_instance = false;
                        this.single_instance_dropdown_open = false;
                        cx.notify();
                    },
                    cx,
                ));
            return Some((DropdownSlot::SingleInstance, 2, list));
        }
        if self.theme_dropdown_open {
            let mut count = 0;
            for index in 0..self.theme_options.len() {
                let option = self.theme_options[index].clone();
                let selected = self.selected_theme_id == option.id;
                list = list.child(Self::dropdown_item(
                    ("preferences-theme-option", index),
                    option.name.clone(),
                    selected,
                    self.dropdown_highlight == index,
                    theme,
                    move |this, _, _, cx| {
                        this.selected_theme_id = option.id.clone();
                        this.theme_dropdown_open = false;
                        cx.notify();
                    },
                    cx,
                ));
                count += 1;
            }
            return Some((DropdownSlot::Theme, count, list));
        }
        if self.image_dropdown_open {
            let mut count = 0;
            for (index, behavior) in IMAGE_PASTE_OPTIONS.into_iter().enumerate() {
                list = list.child(Self::dropdown_item(
                    ("preferences-image-option", index),
                    Self::image_paste_behavior_label(behavior, strings),
                    self.image_paste_behavior == behavior,
                    self.dropdown_highlight == index,
                    theme,
                    move |this, _, _, cx| {
                        if behavior != ImagePasteBehavior::UsePicGo {
                            this.image_paste_fallback = behavior;
                        }
                        this.image_paste_behavior = behavior;
                        this.image_dropdown_open = false;
                        if behavior == ImagePasteBehavior::UsePicGo {
                            this.check_picgo_server(cx);
                        }
                        cx.notify();
                    },
                    cx,
                ));
                count += 1;
            }
            return Some((DropdownSlot::Image, count, list));
        }
        None
    }

    /// Stacks a field label above its full-width control.
    fn labeled_row(&self, label: &str, control: impl IntoElement, theme: &Theme) -> Div {
        let c = &theme.colors;
        let t = &theme.typography;
        div()
            .w_full()
            .min_w(px(0.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .text_size(px(t.dialog_body_size))
                    .font_weight(t.dialog_button_weight.to_font_weight())
                    .text_color(c.dialog_title)
                    .child(SharedString::from(label.to_string())),
            )
            .child(div().w_full().min_w(px(0.0)).child(control))
    }

    /// Builds a fixed-width preference row with a left-aligned body label, a
    /// minimum gap, and a right-aligned control that never shrinks or grows.
    /// The label and control child bounds are recorded under `debug_key` so
    /// tests can assert on the painted children, not just the wrapper.
    fn preference_row(
        debug_key: &str,
        label: &str,
        control: impl IntoElement,
        theme: &Theme,
        width: f32,
        row_children: &Rc<RefCell<std::collections::HashMap<String, PreferenceRowChildren>>>,
    ) -> Div {
        let c = &theme.colors;
        let t = &theme.typography;
        let recorded = row_children.clone();
        let debug_key_owned = debug_key.to_string();
        let key_for_label = format!("preference-row:{debug_key_owned}:label");
        let key_for_control = format!("preference-row:{debug_key_owned}:control");
        let key_for_record = format!("preference-row:{debug_key_owned}");
        let control_selector = key_for_control.clone();
        div()
            .w(px(width))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(PREFERENCE_ROW_GAP))
            .child(
                div()
                    .min_w(px(0.0))
                    .text_size(px(t.dialog_body_size))
                    .text_color(c.dialog_body)
                    .debug_selector(move || key_for_label.clone())
                    .child(SharedString::from(label.to_string())),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .debug_selector(move || control_selector.clone())
                    .child(control),
            )
            .on_children_prepainted(move |child_bounds, _window, _cx| {
                let (Some(label), Some(control)) =
                    (child_bounds.first().copied(), child_bounds.get(1).copied())
                else {
                    return;
                };
                recorded.borrow_mut().insert(
                    key_for_record.clone(),
                    PreferenceRowChildren { label, control },
                );
            })
    }

    /// Returns the configured UI font used for image measurements.
    fn image_measure_font(cx: &App) -> Font {
        FontSettings::ui_font(cx)
    }

    /// The intrinsic advance of a single line of text, shaped with the dialog
    /// body size an Image row label or dropdown trigger value paints with.
    ///
    /// The measurement shapes the string itself rather than trusting a line
    /// layout that may already have been truncated: a truncated layout caches
    /// the clipped width and stops answering intrinsic probes with the whole
    /// string, so the geometry would shrink to whatever the last frame happened
    /// to elide.
    fn text_advance_width(text: &str, window: &Window, theme: &Theme, font: &Font) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        let style = window.text_style();
        let font_size = AbsoluteLength::from(px(theme.typography.dialog_body_size))
            .to_pixels(window.rem_size());
        let run = TextRun {
            len: text.len(),
            font: font.clone(),
            color: style.color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        window
            .text_system()
            .layout_line(text, font_size, std::slice::from_ref(&run), None)
            .width
            .as_f32()
    }

    /// The built-in option labels the image paste dropdown can show, in
    /// dropdown order, localized from `strings`.
    fn image_paste_option_labels(strings: &crate::i18n::I18nStrings) -> [String; 5] {
        IMAGE_PASTE_OPTIONS.map(|behavior| Self::image_paste_behavior_label(behavior, strings))
    }

    /// Measured width of an Image row's trigger: its value text plus the
    /// horizontal padding, caret, inter-child gap, and border.
    fn image_trigger_width_for(value: &str, theme: &Theme, window: &Window, font: &Font) -> f32 {
        Self::text_advance_width(value, window, theme, font)
            + IMAGE_TRIGGER_PADDING_X * 2.0
            + IMAGE_TRIGGER_GAP
            + IMAGE_TRIGGER_CARET_WIDTH
            + theme.dimensions.dialog_border_width * 2.0
    }

    fn image_control_width(
        strings: &crate::i18n::I18nStrings,
        theme: &Theme,
        window: &Window,
        font: &Font,
    ) -> f32 {
        let widest_option = Self::image_paste_option_labels(strings)
            .into_iter()
            .map(|label| Self::image_trigger_width_for(&label, theme, window, font))
            .fold(0.0_f32, f32::max);
        widest_option.clamp(IMAGE_CONTROL_MIN_WIDTH, IMAGE_CONTROL_MAX_WIDTH)
    }

    /// Measured usable width of an Image row's trigger: the widest built-in
    /// option label plus the horizontal padding, caret, inter-child gap, and
    /// border, without applying the control's preferred minimum or maximum.
    fn image_control_usable_width(
        strings: &crate::i18n::I18nStrings,
        theme: &Theme,
        window: &Window,
        font: &Font,
    ) -> f32 {
        let widest_option = Self::image_paste_option_labels(strings)
            .into_iter()
            .map(|label| Self::image_trigger_width_for(&label, theme, window, font))
            .fold(0.0_f32, f32::max);
        widest_option.max(0.0)
    }

    /// Inner content width available to a preference row inside the page
    /// scroller, derived from the containers that wrap `scroll_region` in
    /// `render` so measured Image rows can never outgrow the Image scroll
    /// viewport.
    ///
    /// `render` splits the window into a 30% nav column and a 70% page column;
    /// the page column applies `p(dialog_padding)`, its row stack fills that
    /// width, `scroll_region` reserves `pr(IMAGE_PAGE_HORIZONTAL_CHROME)` for
    /// the scrollbar gutter, and every row is wrapped in a tab frame that draws
    /// a `dialog_border_width` border on each side.
    fn panel_content_width(window: &Window, theme: &Theme) -> f32 {
        let page_column = window.viewport_size().width.as_f32() * 0.7;
        let d = &theme.dimensions;
        let inner = page_column - d.dialog_padding * 2.0;
        (inner - IMAGE_PAGE_HORIZONTAL_CHROME - d.dialog_border_width * 2.0).max(0.0)
    }

    /// The single row geometry every Image page widget shares.
    ///
    /// `row_width` is computed from the union of every row's
    /// `label_width + IMAGE_ROW_GAP + desired_control_width` sum, floored by
    /// `IMAGE_ROW_MIN_WIDTH`, and capped by the scrollable content box so the
    /// rows never paint outside the Image viewport. Each row is classified up
    /// front, the shared row width is still measured from every row's label plus
    /// desired control width, and the paste dropdown, PicGo input, and switch
    /// control widths are then resolved from their own label reservations.
    /// Dropdown rows use the trigger's measured usable width as a floor only
    /// when the row's label still fits in full at that width; otherwise they
    /// keep the preferred floor. Every state of the page (None, the widest
    /// option, and `UsePicGo`) produces the same row width, so label left edges
    /// and control right edges coincide.
    fn image_row_geometry(
        row_specs: &[(ImageRowControlKind, &str, f32, f32)],
        strings: &crate::i18n::I18nStrings,
        window: &Window,
        theme: &Theme,
        font: &Font,
    ) -> ImageRowGeometry {
        let row_specs = row_specs
            .iter()
            .map(|(kind, label, measured_label_width, desired_control_width)| {
                let label_width = if *measured_label_width > 0.0 {
                    *measured_label_width
                } else {
                    Self::text_advance_width(label, window, theme, font)
                };
                (*kind, label_width, *desired_control_width)
            })
            .collect::<Vec<_>>();
        let available_content_width = Self::panel_content_width(window, theme);
        let row_width = row_specs
            .iter()
            .map(|(_, label_width, desired_control_width)| {
                label_width + IMAGE_ROW_GAP + desired_control_width
            })
            .fold(0.0_f32, f32::max)
            .max(IMAGE_ROW_MIN_WIDTH)
            .min(available_content_width);
        let paste_label_width = row_specs
            .iter()
            .filter(|(kind, _, _)| matches!(*kind, ImageRowControlKind::PasteDropdown))
            .map(|(_, label_width, _)| *label_width)
            .fold(0.0_f32, f32::max);
        let picgo_label_width = row_specs
            .iter()
            .filter(|(kind, _, _)| matches!(*kind, ImageRowControlKind::PicgoUrl))
            .map(|(_, label_width, _)| *label_width)
            .fold(0.0_f32, f32::max);
        let switch_label_width = row_specs
            .iter()
            .filter(|(kind, _, _)| matches!(*kind, ImageRowControlKind::Switch))
            .map(|(_, label_width, _)| *label_width)
            .fold(0.0_f32, f32::max);
        let paste_desired_control_width = row_specs
            .iter()
            .find_map(|(kind, _, desired_control_width)| {
                matches!(*kind, ImageRowControlKind::PasteDropdown).then_some(*desired_control_width)
            })
            .unwrap_or(IMAGE_CONTROL_MIN_WIDTH);
        let picgo_desired_control_width = row_specs
            .iter()
            .find_map(|(kind, _, desired_control_width)| {
                matches!(*kind, ImageRowControlKind::PicgoUrl).then_some(*desired_control_width)
            })
            .unwrap_or(IMAGE_CONTROL_MIN_WIDTH);
        let dropdown_usable_width = Self::image_control_usable_width(strings, theme, window, font);
        let paste_control_width = Self::image_row_control_width(
            row_width,
            paste_label_width,
            paste_desired_control_width,
            dropdown_usable_width,
            IMAGE_CONTROL_MIN_WIDTH,
        );
        let picgo_control_width = Self::image_row_control_width(
            row_width,
            picgo_label_width,
            picgo_desired_control_width,
            dropdown_usable_width,
            IMAGE_CONTROL_MIN_WIDTH,
        );
        let switch_control_width = Self::image_row_control_width(
            row_width,
            switch_label_width,
            IMAGE_SWITCH_WIDTH,
            IMAGE_SWITCH_WIDTH,
            IMAGE_SWITCH_WIDTH,
        );
        ImageRowGeometry {
            row_width,
            paste_control_width,
            picgo_control_width,
            switch_control_width,
        }
    }

    /// Resolve an Image row's control width from the row width, its label, a
    /// desired control width, the control's measured usable width, and the
    /// preferred floor. The usable width is only allowed to lower the floor
    /// when the label still fits in full at that width; otherwise the preferred
    /// floor is retained. The result never goes negative.
    fn image_row_control_width(
        row_width: f32,
        label_width: f32,
        desired_control: f32,
        usable_control: f32,
        preferred_floor: f32,
    ) -> f32 {
        let available = (row_width - label_width - IMAGE_ROW_GAP).max(0.0);
        let preferred = preferred_floor.min(row_width * 0.5).max(0.0);
        let usable_floor = usable_control.min(preferred).max(0.0);
        let floor = if label_width + IMAGE_ROW_GAP + usable_floor <= row_width {
            usable_floor
        } else {
            preferred
        };
        desired_control.min(available).max(floor)
    }

    /// Shared row geometry for every Image page widget: a measured fixed-width
    /// row with one label column on the left and one non-shrinking control
    /// column of exactly `control_width` on the right.
    fn image_row(
        debug_key: &str,
        label: &str,
        geometry: ImageRowGeometry,
        control_width: f32,
        control: impl IntoElement,
        theme: &Theme,
        row_children: &Rc<RefCell<std::collections::HashMap<String, PreferenceRowChildren>>>,
    ) -> Div {
        let ImageRowGeometry { row_width, .. } = geometry;
        let c = &theme.colors;
        let t = &theme.typography;
        let recorded = row_children.clone();
        let debug_key_owned = debug_key.to_string();
        let key_for_label = format!("preference-row:{debug_key_owned}:label");
        let key_for_control = format!("preference-row:{debug_key_owned}:control");
        let key_for_record = format!("preference-row:{debug_key_owned}");
        let label_text_key = format!("preference-row:{debug_key_owned}:label-text");
        let control_inner_key = format!("preference-row:{debug_key_owned}:control-inner");
        let control_selector = key_for_control.clone();
        div()
            .w(px(row_width))
            .min_w(px(0.0))
            .flex()
            .items_center()
            .gap(px(IMAGE_ROW_GAP))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .text_size(px(t.dialog_body_size))
                    .text_color(c.dialog_body)
                    .truncate()
                    .debug_selector(move || key_for_label.clone())
                    .child(SharedString::from(label.to_string()))
                    .on_children_prepainted({
                        let label_recorded = recorded.clone();
                        move |child_bounds, _window, _cx| {
                            let Some(text_bounds) = child_bounds.first().copied() else {
                                return;
                            };
                            label_recorded.borrow_mut().insert(
                                label_text_key.clone(),
                                PreferenceRowChildren {
                                    label: text_bounds,
                                    control: text_bounds,
                                },
                            );
                        }
                    }),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .w(px(control_width))
                    .min_w(px(0.0))
                    .flex()
                    .items_center()
                    .justify_end()
                    .debug_selector(move || control_selector.clone())
                    .child(control)
                    .on_children_prepainted({
                        let control_recorded = recorded.clone();
                        let control_inner_key = control_inner_key.clone();
                        move |child_bounds, _window, _cx| {
                            let Some(inner_bounds) = child_bounds.first().copied() else {
                                return;
                            };
                            control_recorded.borrow_mut().insert(
                                control_inner_key.clone(),
                                PreferenceRowChildren {
                                    label: inner_bounds,
                                    control: inner_bounds,
                                },
                            );
                        }
                    }),
            )
            .on_children_prepainted(move |child_bounds, _window, _cx| {
                let (Some(label), Some(control)) =
                    (child_bounds.first().copied(), child_bounds.get(1).copied())
                else {
                    return;
                };
                recorded.borrow_mut().insert(
                    key_for_record.clone(),
                    PreferenceRowChildren { label, control },
                );
            })
    }

    /// Renders the draft startup document policy dropdown.
    fn switch_row(
        &self,
        label: &str,
        checked: bool,
        on_click: fn(&mut Self, &ClickEvent, &mut Window, &mut Context<Self>),
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        self.switch_row_with_width(
            label,
            checked,
            on_click,
            theme,
            cx,
            PREFERENCE_ROW_WIDTH,
        )
    }

    /// Renders a switch row at an explicit fixed row width.
    fn switch_row_with_width(
        &self,
        label: &str,
        checked: bool,
        on_click: fn(&mut Self, &ClickEvent, &mut Window, &mut Context<Self>),
        theme: &Theme,
        cx: &mut Context<Self>,
        width: f32,
    ) -> Div {
        Self::preference_row(
            &format!("switch:{label}"),
            label,
            Self::switch_control(label, checked, on_click, cx),
            theme,
            width,
            &self.preference_row_children,
        )
    }

    /// The switch element shared by the fixed-width preference rows and the
    /// measured Image rows, so both keep the same toggle styling and element
    /// ids.
    fn switch_control(
        label: &str,
        checked: bool,
        on_click: fn(&mut Self, &ClickEvent, &mut Window, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) -> Switch {
        Switch::new(ElementId::Name(
            format!("preferences-toggle-{}", label).into(),
        ))
        .checked(checked)
        .on_click(cx.listener(on_click))
    }

    /// Renders a switch on the Image page with a control column sized to the
    /// gpui switch's intrinsic width.
    fn image_switch_row(
        &self,
        label: &str,
        checked: bool,
        on_click: fn(&mut Self, &ClickEvent, &mut Window, &mut Context<Self>),
        theme: &Theme,
        geometry: ImageRowGeometry,
        control_width: f32,
        cx: &mut Context<Self>,
    ) -> Div {
        Self::image_row(
            &format!("switch:{label}"),
            label,
            geometry,
            control_width,
            Self::switch_control(label, checked, on_click, cx),
            theme,
            &self.preference_row_children,
        )
    }

    /// Renders the trigger button for a row-level dropdown, sized to an
    /// explicit width. The value text elides inside the trigger instead of
    /// painting past its box, and the caret never shrinks.
    fn sized_dropdown_button(
        id: &'static str,
        label: String,
        theme: &Theme,
        width: f32,
        on_click: fn(&mut Self, &ClickEvent, &mut Window, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let c = &theme.colors;
        let d = &theme.dimensions;
        let t = &theme.typography;
        div()
            .w(px(width))
            .min_w(px(0.0))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(IMAGE_TRIGGER_GAP))
            .min_h(px(36.0))
            .px(px(IMAGE_TRIGGER_PADDING_X))
            .overflow_hidden()
            .rounded(px(d.menu_item_radius))
            .border(px(d.dialog_border_width))
            .border_color(c.dialog_border)
            .bg(c.dialog_secondary_button_bg)
            .hover(|this| this.bg(c.dialog_secondary_button_hover))
            .cursor_pointer()
            .text_size(px(t.dialog_body_size))
            .text_color(c.dialog_body)
            .id(id)
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .truncate()
                    .child(label),
            )
            .child(div().flex_shrink_0().child("v"))
            .on_click(cx.listener(on_click))
    }

    fn render_startup_page(
        &self,
        theme: &Theme,
        strings: &crate::i18n::I18nStrings,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let selected = match self.startup_open {
            StartupOpenPreference::NewFile => strings.preferences_startup_new_file.clone(),
            StartupOpenPreference::LastOpenedFile => {
                strings.preferences_startup_last_opened_file.clone()
            }
        };
        let weak = cx.entity().downgrade();
        let dropdown = div()
            .w_full()
            .min_w(px(0.0))
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(self.tab_target("prefs-tab-startup-open", window, theme,
                self.track_dropdown_trigger(
                    DropdownSlot::Startup,
                    Self::dropdown_button(
                        "preferences-startup-dropdown",
                        selected,
                        theme,
                        Self::toggle_startup_dropdown,
                        cx,
                    ),
                    weak,
                ),
            ));
        self.labeled_row(&strings.preferences_startup_option, dropdown, theme)
    }

    fn render_foreground_page(
        &self,
        theme: &Theme,
        strings: &crate::i18n::I18nStrings,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let selected = if self.foreground_on_launch {
            strings.preferences_foreground_enabled.clone()
        } else {
            strings.preferences_foreground_disabled.clone()
        };
        let weak = cx.entity().downgrade();
        let dropdown = div()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(self.tab_target("prefs-tab-foreground", window, theme,
                self.track_dropdown_trigger(
                    DropdownSlot::Foreground,
                    Self::dropdown_button(
                        "preferences-foreground-dropdown",
                        selected,
                        theme,
                        Self::toggle_foreground_dropdown,
                        cx,
                    ),
                    weak,
                ),
            ));
        self.labeled_row(&strings.preferences_foreground_option, dropdown, theme)
    }

    fn render_single_instance_page(
        &self,
        theme: &Theme,
        strings: &crate::i18n::I18nStrings,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let selected = if self.single_instance {
            strings.preferences_single_instance_shared.clone()
        } else {
            strings.preferences_single_instance_separate.clone()
        };
        let weak = cx.entity().downgrade();
        let dropdown = div()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(self.tab_target("prefs-tab-single-instance", window, theme,
                self.track_dropdown_trigger(
                    DropdownSlot::SingleInstance,
                    Self::dropdown_button(
                        "preferences-single-instance-dropdown",
                        selected,
                        theme,
                        Self::toggle_single_instance_dropdown,
                        cx,
                    ),
                    weak,
                ),
            ));
        div()
            .w_full()
            .min_w(px(0.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(self.labeled_row(&strings.preferences_single_instance_option, dropdown, theme))
            .child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .text_size(px(theme.typography.dialog_body_size))
                    .text_color(theme.colors.dialog_muted)
                    .child(strings.preferences_single_instance_hint.clone()),
            )
    }

    /// Renders theme selection, font inputs, syntax errors, and availability warnings.
    fn render_theme_page(
        &self,
        theme: &Theme,
        strings: &crate::i18n::I18nStrings,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let weak = cx.entity().downgrade();
        let dropdown = div()
            .w_full()
            .min_w(px(0.0))
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(self.tab_target("prefs-tab-theme", window, theme,
                self.track_dropdown_trigger(
                    DropdownSlot::Theme,
                    Self::dropdown_button(
                        "preferences-theme-dropdown",
                        self.selected_theme_name(),
                        theme,
                        Self::toggle_theme_dropdown,
                        cx,
                    ),
                    weak,
                ),
            ));
        let c = &theme.colors;
        let t = &theme.typography;
        let font_error = self.font_validation_error(strings);
        let warning = |uses_system_default: bool| {
            if !uses_system_default {
                div().into_any_element()
            } else {
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .text_size(px((t.dialog_body_size - 2.).max(10.)))
                    .text_color(c.callout_warning_border)
                    .child(strings.preferences_font_unavailable_template.clone())
                    .into_any_element()
            }
        };
        let fields = div()
            .w_full()
            .min_w(px(0.0))
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(self.labeled_row(
                &strings.preferences_font_body,
                self.field_tab_target(
                    "prefs-tab-font-body",
                    window,
                    theme,
                    self.body_font_input.clone(),
                ),
                theme,
            ))
            .child(warning(
                font_error.is_none() && self.font_uses_system_default[0],
            ))
            .child(self.labeled_row(
                &strings.preferences_font_code,
                self.field_tab_target(
                    "prefs-tab-font-code",
                    window,
                    theme,
                    self.code_font_input.clone(),
                ),
                theme,
            ))
            .child(warning(
                font_error.is_none() && self.font_uses_system_default[1],
            ))
            .child(self.labeled_row(
                &strings.preferences_font_ui,
                self.field_tab_target(
                    "prefs-tab-font-ui",
                    window,
                    theme,
                    self.ui_font_input.clone(),
                ),
                theme,
            ))
            .child(warning(
                font_error.is_none() && self.font_uses_system_default[2],
            ))
            .when_some(font_error, |this, error| {
                this.child(
                    div()
                        .w_full()
                        .min_w(px(0.0))
                        .text_size(px(t.dialog_body_size))
                        .text_color(c.dialog_danger_button_bg)
                        .child(error),
                )
            });
        div()
            .flex()
            .flex_col()
            .gap(px(18.))
            .child(self.labeled_row(&strings.preferences_local_theme, dropdown, theme))
            .child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .text_size(px((t.dialog_body_size - 2.).max(10.)))
                    .text_color(c.dialog_muted)
                    .child(strings.preferences_font_help.clone()),
            )
            .child(fields)
    }

    /// Resolves the localized label for an image storage policy.
    fn image_paste_behavior_label(
        behavior: ImagePasteBehavior,
        strings: &crate::i18n::I18nStrings,
    ) -> String {
        match behavior {
            ImagePasteBehavior::None => strings.preferences_image_paste_none.clone(),
            ImagePasteBehavior::CopyToDocumentFolder => strings
                .preferences_image_paste_copy_to_document_folder
                .clone(),
            ImagePasteBehavior::CopyToAssetsFolder => strings
                .preferences_image_paste_copy_to_assets_folder
                .clone(),
            ImagePasteBehavior::CopyToNamedAssetsFolder => strings
                .preferences_image_paste_copy_to_named_assets_folder
                .clone(),
            ImagePasteBehavior::UsePicGo => strings.preferences_image_paste_picgo.clone(),
        }
    }

    /// Renders the clipboard image storage policy dropdown.
    fn render_image_page(
        &self,
        theme: &Theme,
        strings: &crate::i18n::I18nStrings,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let content = div().w_full().flex().flex_col().gap(px(14.0));
        let ui_font = Self::image_measure_font(cx);
        let current_option = Self::image_paste_behavior_label(self.image_paste_behavior, strings);
        let paste_control_width = Self::image_control_width(strings, theme, window, &ui_font);
        let picgo_control_width = Self::image_control_width(strings, theme, window, &ui_font);
        let row_specs = [
            (
                ImageRowControlKind::PasteDropdown,
                strings.preferences_image_paste_behavior.as_str(),
                0.0_f32,
                paste_control_width,
            ),
            (
                ImageRowControlKind::Switch,
                strings.preferences_reveal_image_source_on_click.as_str(),
                0.0_f32,
                IMAGE_SWITCH_WIDTH,
            ),
            (
                ImageRowControlKind::Switch,
                strings
                    .preferences_reveal_diagram_source_on_double_click
                    .as_str(),
                0.0_f32,
                IMAGE_SWITCH_WIDTH,
            ),
            (
                ImageRowControlKind::PicgoUrl,
                strings.preferences_picgo_server_url.as_str(),
                0.0_f32,
                picgo_control_width,
            ),
        ];
        let geometry = Self::image_row_geometry(&row_specs, strings, window, theme, &ui_font);
        let weak = cx.entity().downgrade();
        let mut rows = div().flex().flex_col().items_center().gap(px(12.0));
        if self.image_paste_behavior == ImagePasteBehavior::UsePicGo {
            rows = rows.child(self.field_tab_target(
                "prefs-tab-image-picgo-url",
                window,
                theme,
                Self::image_row(
                    "image-picgo-url",
                    &strings.preferences_picgo_server_url,
                    geometry,
                    geometry.picgo_control_width,
                    self.picgo_server_input.clone(),
                    theme,
                    &self.preference_row_children,
                ),
            ));
        }
        rows = rows
            .child(self.tab_target(
                "prefs-tab-image-paste-action",
                window,
                theme,
                Self::image_row(
                    "image-paste-behavior",
                    &strings.preferences_image_paste_behavior,
                    geometry,
                    geometry.paste_control_width,
                    self.track_dropdown_trigger(
                        DropdownSlot::Image,
                        Self::sized_dropdown_button(
                            "preferences-image-dropdown",
                            current_option,
                            theme,
                            geometry.paste_control_width,
                            Self::toggle_image_dropdown,
                            cx,
                        ),
                        weak,
                    ),
                    theme,
                    &self.preference_row_children,
                ),
            ))
            .child(self.tab_target(
                "prefs-tab-image-reveal-on-click",
                window,
                theme,
                self.image_switch_row(
                    &strings.preferences_reveal_image_source_on_click,
                    self.reveal_image_source_on_click,
                    |this, _, window, cx| this.toggle_reveal_image_source_on_click(window, cx),
                    theme,
                    geometry,
                    geometry.switch_control_width,
                    cx,
                ),
            ))
            .child(self.tab_target(
                "prefs-tab-image-reveal-diagram-source",
                window,
                theme,
                self.image_switch_row(
                    &strings.preferences_reveal_diagram_source_on_double_click,
                    self.reveal_diagram_source_on_double_click,
                    |this, _, window, cx| {
                        this.toggle_reveal_diagram_source_on_double_click(window, cx)
                    },
                    theme,
                    geometry,
                    geometry.switch_control_width,
                    cx,
                ),
            ));
        let content = content.child(rows);
        if self.image_paste_behavior == ImagePasteBehavior::UsePicGo {
            let status = match self.picgo_status {
                PicGoStatus::Checking => &strings.preferences_picgo_checking,
                PicGoStatus::Available => &strings.preferences_picgo_available,
                PicGoStatus::Legacy => &strings.preferences_picgo_legacy,
                PicGoStatus::Unavailable => &strings.preferences_picgo_unavailable,
            };
            return content.child(
                div()
                    .debug_selector(|| "preferences-image-picgo-status".to_string())
                    .text_size(px(theme.typography.dialog_body_size))
                    .text_color(theme.colors.dialog_muted)
                    .child(status.clone())
                    .on_children_prepainted({
                        let recorded = self.preference_row_children.clone();
                        move |child_bounds, _window, _cx| {
                            let Some(bounds) = child_bounds.first().copied() else {
                                return;
                            };
                            recorded.borrow_mut().insert(
                                "preference-row:image-picgo-status".to_string(),
                                PreferenceRowChildren {
                                    label: bounds,
                                    control: bounds,
                                },
                            );
                        }
                    }),
            );
        }
        content
    }

    fn render_editor_page(
        &self,
        theme: &Theme,
        strings: &crate::i18n::I18nStrings,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        div()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(12.0))
            .child(self.tab_target(
                "prefs-tab-editor-reveal-source-on-focus",
                window,
                theme,
                self.switch_row(
                    &strings.preferences_reveal_source_on_focus,
                    self.reveal_source_on_focus,
                    |this, _, window, cx| this.toggle_reveal_source_on_focus(window, cx),
                    theme,
                    cx,
                ),
            ))
            .child(self.tab_target(
                "prefs-tab-editor-show-table-headers",
                window,
                theme,
                self.switch_row(
                    &strings.preferences_show_table_headers,
                    self.show_table_headers,
                    |this, _, window, cx| this.toggle_show_table_headers(window, cx),
                    theme,
                    cx,
                ),
            ))
            .child(self.tab_target(
                "prefs-tab-editor-tables-as-markdown",
                window,
                theme,
                self.switch_row(
                    &strings.preferences_edit_tables_as_markdown,
                    self.edit_tables_as_markdown,
                    |this, _, window, cx| this.toggle_edit_tables_as_markdown(window, cx),
                    theme,
                    cx,
                ),
            ))
    }

    /// Resolves the localized heading for a shortcut category.
    fn shortcut_category_label(
        category: ShortcutCategory,
        strings: &crate::i18n::I18nStrings,
    ) -> String {
        match category {
            ShortcutCategory::File => strings.preferences_shortcuts_group_file.clone(),
            ShortcutCategory::Edit => strings.preferences_shortcuts_group_edit.clone(),
            ShortcutCategory::Navigation => strings.preferences_shortcuts_group_navigation.clone(),
            ShortcutCategory::Formatting => strings.preferences_shortcuts_group_formatting.clone(),
            ShortcutCategory::Block => strings.preferences_shortcuts_group_block.clone(),
            ShortcutCategory::Other => strings.preferences_shortcuts_group_other.clone(),
        }
    }

    /// Resolves the localized preferences label for a shortcut command.
    fn shortcut_command_label(
        command: ShortcutCommand,
        strings: &crate::i18n::I18nStrings,
    ) -> String {
        match command {
            ShortcutCommand::Newline => strings.preferences_shortcut_newline.clone(),
            ShortcutCommand::DeleteBack => strings.preferences_shortcut_delete_back.clone(),
            ShortcutCommand::Delete => strings.preferences_shortcut_delete.clone(),
            ShortcutCommand::WordDeleteBack => {
                strings.preferences_shortcut_word_delete_back.clone()
            }
            ShortcutCommand::WordDeleteForward => {
                strings.preferences_shortcut_word_delete_forward.clone()
            }
            ShortcutCommand::DeleteToLineStart => {
                strings.preferences_shortcut_delete_to_line_start.clone()
            }
            ShortcutCommand::DeleteToLineEnd => {
                strings.preferences_shortcut_delete_to_line_end.clone()
            }
            ShortcutCommand::FocusPrev => strings.preferences_shortcut_focus_prev.clone(),
            ShortcutCommand::FocusNext => strings.preferences_shortcut_focus_next.clone(),
            ShortcutCommand::MoveLeft => strings.preferences_shortcut_move_left.clone(),
            ShortcutCommand::MoveRight => strings.preferences_shortcut_move_right.clone(),
            ShortcutCommand::WordMoveLeft => strings.preferences_shortcut_word_move_left.clone(),
            ShortcutCommand::WordMoveRight => strings.preferences_shortcut_word_move_right.clone(),
            ShortcutCommand::Home => strings.preferences_shortcut_home.clone(),
            ShortcutCommand::End => strings.preferences_shortcut_end.clone(),
            ShortcutCommand::BlockUp => strings.preferences_shortcut_block_up.clone(),
            ShortcutCommand::BlockDown => strings.preferences_shortcut_block_down.clone(),
            ShortcutCommand::PageUp => strings.preferences_shortcut_page_up.clone(),
            ShortcutCommand::PageDown => strings.preferences_shortcut_page_down.clone(),
            ShortcutCommand::JumpToTop => strings.preferences_shortcut_jump_to_top.clone(),
            ShortcutCommand::JumpToBottom => strings.preferences_shortcut_jump_to_bottom.clone(),
            ShortcutCommand::SelectLeft => strings.preferences_shortcut_select_left.clone(),
            ShortcutCommand::SelectRight => strings.preferences_shortcut_select_right.clone(),
            ShortcutCommand::SelectUp => strings.preferences_shortcut_select_up.clone(),
            ShortcutCommand::SelectDown => strings.preferences_shortcut_select_down.clone(),
            ShortcutCommand::SelectPageUp => {
                strings.preferences_shortcut_select_page_up.clone()
            }
            ShortcutCommand::SelectPageDown => {
                strings.preferences_shortcut_select_page_down.clone()
            }
            ShortcutCommand::WordSelectLeft => {
                strings.preferences_shortcut_word_select_left.clone()
            }
            ShortcutCommand::WordSelectRight => {
                strings.preferences_shortcut_word_select_right.clone()
            }
            ShortcutCommand::SelectHome => strings.preferences_shortcut_select_home.clone(),
            ShortcutCommand::SelectEnd => strings.preferences_shortcut_select_end.clone(),
            ShortcutCommand::SelectBlockUp => {
                strings.preferences_shortcut_select_block_up.clone()
            }
            ShortcutCommand::SelectBlockDown => {
                strings.preferences_shortcut_select_block_down.clone()
            }
            ShortcutCommand::SelectDocumentStart => {
                strings.preferences_shortcut_select_document_start.clone()
            }
            ShortcutCommand::SelectDocumentEnd => {
                strings.preferences_shortcut_select_document_end.clone()
            }
            ShortcutCommand::SelectAll => strings.preferences_shortcut_select_all.clone(),
            ShortcutCommand::Copy => strings.preferences_shortcut_copy.clone(),
            ShortcutCommand::Cut => strings.preferences_shortcut_cut.clone(),
            ShortcutCommand::Paste => strings.preferences_shortcut_paste.clone(),
            ShortcutCommand::Undo => strings.preferences_shortcut_undo.clone(),
            ShortcutCommand::Redo => strings.preferences_shortcut_redo.clone(),
            ShortcutCommand::BoldSelection => strings.preferences_shortcut_bold_selection.clone(),
            ShortcutCommand::ItalicSelection => {
                strings.preferences_shortcut_italic_selection.clone()
            }
            ShortcutCommand::UnderlineSelection => {
                strings.preferences_shortcut_underline_selection.clone()
            }
            ShortcutCommand::CodeSelection => strings.preferences_shortcut_code_selection.clone(),
            ShortcutCommand::IndentBlock => strings.preferences_shortcut_indent_block.clone(),
            ShortcutCommand::OutdentBlock => strings.preferences_shortcut_outdent_block.clone(),
            ShortcutCommand::ExitCodeBlock => strings.preferences_shortcut_exit_code_block.clone(),
            ShortcutCommand::SaveDocument => strings.preferences_shortcut_save_document.clone(),
            ShortcutCommand::SaveDocumentAs => {
                strings.preferences_shortcut_save_document_as.clone()
            }
            ShortcutCommand::NewWindow => strings.preferences_shortcut_new_window.clone(),
            ShortcutCommand::OpenFile => strings.preferences_shortcut_open_file.clone(),
            ShortcutCommand::OpenFolder => strings.menu_open_folder.clone(),
            ShortcutCommand::OpenPreferences => strings.menu_preferences.clone(),
            ShortcutCommand::QuitApplication => {
                strings.preferences_shortcut_quit_application.clone()
            }
            ShortcutCommand::CloseWindow => strings.preferences_shortcut_close_window.clone(),
            ShortcutCommand::DismissTransientUi => {
                strings.preferences_shortcut_dismiss_transient_ui.clone()
            }
            ShortcutCommand::ToggleViewMode => {
                strings.preferences_shortcut_toggle_view_mode.clone()
            }
            ShortcutCommand::ToggleWorkspace => {
                strings.preferences_shortcut_toggle_workspace.clone()
            }
            ShortcutCommand::CycleWorkspaceFocus => {
                strings.preferences_shortcut_cycle_workspace_focus.clone()
            }
            ShortcutCommand::SelectNextWindow => strings.menu_next_window.clone(),
            ShortcutCommand::SelectPreviousWindow => strings.menu_previous_window.clone(),
            ShortcutCommand::Find => strings.preferences_shortcut_find.clone(),
            ShortcutCommand::FindNext => strings.preferences_shortcut_find_next.clone(),
            ShortcutCommand::FindPrevious => strings.preferences_shortcut_find_previous.clone(),
            ShortcutCommand::Replace => strings.preferences_shortcut_replace.clone(),
            ShortcutCommand::ReplaceAll => strings.preferences_shortcut_replace_all.clone(),
        }
    }

    /// Replaces every occurrence of one placeholder in a localized message.
    fn format_template(template: &str, key: &str, value: &str) -> String {
        template.replace(key, value)
    }

    /// Arms a command for key capture and focuses the window-level receiver.
    fn begin_recording_shortcut(
        &mut self,
        command: ShortcutCommand,
        _: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.recording_shortcut = Some(command);
        self.shortcut_error = None;
        // Arming recording appends a prompt chip after the row's existing
        // chips without removing or reindexing any of them, so a stored hover
        // still names the chip under the pointer and keeps its remove control
        // usable while recording.
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    /// Resolved key lists of every shortcut row rendered at or above `hovered`,
    /// in the page's render order.
    ///
    /// Returns `None` when nothing is hovered or the stored row index no longer
    /// names a rendered row, so the caller has nothing to reconcile.
    fn resolved_shortcut_keys_up_to(
        &self,
        hovered: Option<(usize, usize)>,
    ) -> Option<Vec<Vec<String>>> {
        let (row, _) = hovered?;
        let definitions = Self::ordered_shortcut_definitions();
        let rows = row.checked_add(1)?;
        if rows > definitions.len() {
            return None;
        }
        Some(
            definitions
                .iter()
                .take(rows)
                .map(|definition| resolved_shortcut_keys(&self.keybindings, definition.command))
                .collect(),
        )
    }

    /// Restores a command's defaults and reclaims only the conflicting keys from
    /// other commands' overrides, as one canonical draft update.
    fn reset_shortcut(
        &mut self,
        command: ShortcutCommand,
        _: &ClickEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Reset can reclaim keys from other commands' overrides, so rows above
        // the pointer may shrink and shift the hovered row out from under it.
        // Snapshot the hover and the resolved keys of every row at or above it
        // so the hover can be reconciled after the reset lands.
        let hovered = self.hovered_shortcut_chip;
        let before = Self::resolved_shortcut_keys_up_to(self, hovered);
        self.keybindings = reset_shortcut_key(&self.keybindings, command);
        // A stored (row, key_index) hover still names the chip under the pointer
        // only when the hovered row and every row rendered above it keep an
        // identical resolved key list: the chip keeps its element id and cannot
        // have shifted out from under the pointer. GPUI only fires hover-enter on
        // an element change, so an unchanged chip would otherwise lose its remove
        // control until the pointer leaves and re-enters.
        match (before, Self::resolved_shortcut_keys_up_to(self, hovered)) {
            (Some(before), Some(after)) if before == after => {}
            _ => self.hovered_shortcut_chip = None,
        }
        // Reset ends any armed recording state, regardless of which command was
        // being recorded, so the next keystroke is not captured.
        self.recording_shortcut = None;
        self.shortcut_error = None;
        cx.notify();
    }

    /// Removes one keystroke from a command's draft override, leaving the command
    /// unbound when that was its last key.
    fn remove_shortcut_key_at(
        &mut self,
        command: ShortcutCommand,
        key_index: usize,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let resolved = resolved_shortcut_keys(&self.keybindings, command);
        if key_index >= resolved.len() {
            return false;
        }
        self.keybindings = remove_shortcut_key(&self.keybindings, command, key_index);
        // Every chip after the removed index shifts down, so an index-based
        // hover can no longer name the chip the pointer is over.
        self.hovered_shortcut_chip = None;
        if self.recording_shortcut == Some(command) {
            self.recording_shortcut = None;
        }
        self.shortcut_error = None;
        cx.notify();
        true
    }

    /// Click handler for a chip's remove control. Removes the keystroke first,
    /// then hands keyboard focus to a control in the same row that survives the
    /// removal: the row's Record tab stop.
    fn remove_shortcut_chip(
        &mut self,
        command: ShortcutCommand,
        index: usize,
        key_index: usize,
        _: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.remove_shortcut_key_at(command, key_index, window, cx) {
            return;
        }
        // The remove control disappears with the chip, so focus must land on a
        // surviving in-row tab stop instead of the deleted control.
        let record_key = format!("prefs-tab-shortcut-{index}-record");
        self.focus_clicked_tab(&record_key, window, cx);
    }

    /// Captures a nonrepeated key, rejecting invalid/conflicting bindings; Escape cancels.
    fn capture_shortcut_key(
        &mut self,
        event: &KeyDownEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(command) = self.recording_shortcut else {
            return;
        };
        cx.stop_propagation();
        if event.is_held {
            return;
        }

        let key = event.keystroke.unparse();
        if key == "escape" {
            self.recording_shortcut = None;
            self.shortcut_error = None;
            cx.notify();
            return;
        }

        let Some(keys) = normalize_shortcut_keys(std::slice::from_ref(&key)) else {
            let strings = cx.global::<I18nManager>().strings();
            self.shortcut_error = Some(Self::format_template(
                &strings.preferences_shortcut_invalid_template,
                "{shortcut}",
                &key,
            ));
            cx.notify();
            return;
        };

        if let Some(conflict) = shortcut_conflict_for(command, &keys, &self.keybindings) {
            let strings = cx.global::<I18nManager>().strings();
            let label = Self::shortcut_command_label(conflict.command, strings);
            self.shortcut_error = Some(Self::format_template(
                &strings.preferences_shortcut_conflict_template,
                "{command}",
                &label,
            ));
            cx.notify();
            return;
        }

        // Recording appends to the command's existing resolved keys instead of
        // replacing them, so previously assigned chips stay in place.
        if let Some(updated) = append_shortcut_key(&self.keybindings, command, &key) {
            self.keybindings = updated;
            // Appending only adds trailing chips in the target row, so each
            // surviving chip keeps its (row, key_index) and element id
            // (preferences-shortcut-chip-{index}-{key_index}-{key}). Preserve
            // hover until prepaint can hit-test the current frame's bounds:
            // a key-list change in an earlier row need not move the chip.
        }
        self.recording_shortcut = None;
        self.shortcut_error = None;
        cx.notify();
    }

    /// Builds a compact shortcut-key or recording-state label.
    fn shortcut_chip(label: &str, theme: &Theme) -> impl IntoElement {
        let c = &theme.colors;
        let d = &theme.dimensions;
        let t = &theme.typography;
        div()
            .min_w(px(58.0))
            .h(px(24.0))
            .px(px(8.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px((d.menu_item_radius - 1.0).max(0.0)))
            .border(px(d.dialog_border_width))
            .border_color(c.dialog_border)
            .bg(c.code_bg)
            .text_size(px((t.dialog_body_size - 1.0).max(10.0)))
            .text_color(c.code_text)
            .child(SharedString::from(label.to_string()))
    }

    /// Builds one assigned keystroke's chip shell. The remove control is laid out
    /// inside the chip and only becomes visible while the pointer hovers the chip.
    fn shortcut_key_chip(
        &self,
        id: &str,
        debug_selector: String,
        label_selector: String,
        label: &str,
        theme: &Theme,
        on_hover: impl Fn(&bool, &mut Window, &mut App) + 'static,
    ) -> Stateful<Div> {
        let c = &theme.colors;
        let d = &theme.dimensions;
        let t = &theme.typography;
        div()
            .id(id.to_string())
            .debug_selector(move || debug_selector.clone())
            .group(SharedString::from(format!("shortcut-chip-{id}")))
            .h(px(24.0))
            .min_w(px(58.0))
            .pl(px(8.0))
            .pr(px(4.0))
            .flex()
            .items_center()
            .justify_center()
            .gap(px(4.0))
            .overflow_hidden()
            .flex_shrink_0()
            .rounded(px((d.menu_item_radius - 1.0).max(0.0)))
            .border(px(d.dialog_border_width))
            .border_color(c.dialog_border)
            .bg(c.code_bg)
            .text_size(px((t.dialog_body_size - 1.0).max(10.0)))
            .text_color(c.code_text)
            .child(
                div()
                    .min_w(px(0.0))
                    .flex_1()
                    .truncate()
                    .debug_selector(move || label_selector.clone())
                    .child(SharedString::from(label.to_string())),
            )
            .on_hover(on_hover)
    }

    /// Builds a chip's remove control. It stays laid out at all times so its
    /// bounds can be measured; `hovered` only drives whether it is visible and
    /// accepts clicks, so the reveal state is part of the rendered tree. The
    /// painted child is the close glyph; the localized label only names the
    /// control for assistive technology and the hover tooltip.
    fn shortcut_remove_button(
        id: String,
        label: String,
        hovered: bool,
        theme: &Theme,
        on_click: impl Fn(&mut Self, &ClickEvent, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let c = &theme.colors;
        let tooltip_label: SharedString = label.clone().into();
        div()
            .child(
                div()
                    .id(id.clone())
                    .debug_selector(move || id.clone())
                    .role(gpui::Role::Button)
                    .aria_label(SharedString::from(label.clone()))
                    .aria_description(SharedString::from(label))
                    .flex()
                    .flex_shrink_0()
                    .size(px(14.0))
                    .items_center()
                    .justify_center()
                    .rounded(px(3.0))
                    .text_size(px(10.0))
                    .text_color(c.dialog_muted)
                    .opacity(if hovered { 1.0 } else { 0.0 })
                    .when(hovered, |button| {
                        button
                            .cursor_pointer()
                            .on_click(cx.listener(on_click))
                            .tooltip({
                                let bg = c.dialog_surface;
                                let fg = c.dialog_body;
                                let border = c.dialog_border;
                                move |_window, cx| {
                                    let label = tooltip_label.clone();
                                    cx.new(|_| ShortcutRemoveTooltip {
                                        label,
                                        bg,
                                        fg,
                                        border,
                                    })
                                    .into()
                                }
                            })
                    })
                    .child(SharedString::from(shortcut_remove_glyph())),
            )
            .debug_selector(move || {
                format!("{SHORTCUT_REMOVE_DEBUG_PREFIX}{}", if hovered { "on" } else { "off" })
            })
    }

    /// Builds a shortcut row's record or reset button.
    fn shortcut_action_button(
        id: impl Into<ElementId>,
        debug_selector: String,
        label: String,
        theme: &Theme,
        on_click: impl Fn(&mut Self, &ClickEvent, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let c = &theme.colors;
        let d = &theme.dimensions;
        let t = &theme.typography;
        div()
            .id(id)
            .debug_selector(move || debug_selector.clone())
            .h(px(28.0))
            .px(px(10.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px((d.dialog_radius - 5.0).max(0.0)))
            .border(px(d.dialog_border_width))
            .border_color(c.dialog_border)
            .bg(c.dialog_secondary_button_bg)
            .hover(|this| this.bg(c.dialog_secondary_button_hover))
            .cursor_pointer()
            .text_size(px((t.dialog_button_size - 1.0).max(10.0)))
            .font_weight(t.dialog_button_weight.to_font_weight())
            .text_color(c.dialog_secondary_button_text)
            .child(label)
            .on_click(cx.listener(on_click))
    }

    /// Renders one command's resolved keys and record/reset controls.
    fn render_shortcut_row(
        &self,
        index: usize,
        definition: ShortcutDefinition,
        theme: &Theme,
        strings: &crate::i18n::I18nStrings,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let c = &theme.colors;
        let d = &theme.dimensions;
        let t = &theme.typography;
        let is_recording = self.recording_shortcut == Some(definition.command);
        let keys = resolved_shortcut_keys(&self.keybindings, definition.command);
        let label = Self::shortcut_command_label(definition.command, strings);
        let command = definition.command;

        let mut chips = div()
            .flex()
            .flex_1()
            .min_w(px(0.0))
            .flex_wrap()
            .gap(px(6.0));
        // Assigned-key chips render unconditionally: arming recording does not
        // unassign any keystroke, so existing chips (and their remove controls)
        // stay visible, hoverable, and removable while recording.
        for (key_index, key) in keys.iter().enumerate() {
            // The chip's element id carries the keystroke it shows, so a chip
            // that survives a removal as a different keystroke is a fresh
            // element: its hover listener runs again when the pointer lands
            // on it instead of reusing the previous chip's hover state.
            let chip_id = format!("preferences-shortcut-chip-{index}-{key_index}-{key}");
            let remove_key = (index, key_index);
            let chip = self.shortcut_key_chip(
                &chip_id,
                format!("shortcut-chip:{index}:{key_index}"),
                format!("shortcut-label:{index}:{key_index}"),
                key,
                theme,
                cx.listener(move |this, hovered: &bool, window: &mut Window, cx| {
                    // Keyboard input suppresses hover in GPUI's input-modality
                    // aware hit testing, which would end a hover that is still
                    // physically live: after a keyboard-activated Reset in
                    // another row preserves this chip's hover, the deferred
                    // modality-driven hover-end would immediately drop it and
                    // hide the remove control under the pointer. Ignore a
                    // hover-end that no pointer movement caused while the
                    // pointer is still inside the chip.
                    if !*hovered
                        && window.last_input_was_keyboard()
                        && this
                            .shortcut_chip_bounds
                            .borrow()
                            .get(&remove_key)
                            .is_some_and(|bounds| bounds.contains(&window.mouse_position()))
                    {
                        return;
                    }
                    let next = if *hovered { Some(remove_key) } else { None };
                    // Leaving a chip only clears hover when this chip owns it,
                    // so a stale un-hover of another chip cannot hide the
                    // remove control of the chip still under the pointer.
                    let owns = *hovered || this.hovered_shortcut_chip == Some(remove_key);
                    if owns && this.hovered_shortcut_chip != next {
                        this.hovered_shortcut_chip = next;
                        cx.notify();
                    }
                }),
            );
            // Every chip carries a remove control, no matter how many
            // keystrokes a command has accumulated. Only the keyboard
            // tab stop and its focus ring depend on the fixed-size tab
            // registry; pointer removal works for any index.
            let remove_tab_key = shortcut_remove_tab_key(index, key_index);
            let remove_id = format!("preferences-shortcut-remove-{index}-{key_index}");
            let remove_button = Self::shortcut_remove_button(
                remove_id,
                strings.preferences_shortcut_remove.clone(),
                self.hovered_shortcut_chip == Some(remove_key),
                theme,
                move |this, event, window, cx| {
                    this.remove_shortcut_chip(command, index, key_index, event, window, cx)
                },
                cx,
            );
            let chip = if self.has_tab_handle(&remove_tab_key) {
                chip.child(self.tab_target(&remove_tab_key, window, theme, remove_button))
            } else {
                chip.child(remove_button)
            };
            // Record the chip's painted bounds so the hover listener above can
            // tell a modality-driven hover-end from the pointer actually
            // leaving the chip. Also reconcile a stored hover if layout moved
            // the chip away from a resting pointer.
            let recorded_bounds = self.shortcut_chip_bounds.clone();
            let weak = cx.entity().downgrade();
            chips = chips.child(div().child(chip).on_children_prepainted(
                move |child_bounds, window, cx| {
                    let Some(child) = child_bounds.first() else {
                        return;
                    };
                    recorded_bounds.borrow_mut().insert(remove_key, *child);
                    if !child.contains(&window.mouse_position()) {
                        let Some(entity) = weak.upgrade() else {
                            return;
                        };
                        entity.update(cx, |this, cx| {
                            if this.hovered_shortcut_chip == Some(remove_key) {
                                this.hovered_shortcut_chip = None;
                                cx.notify();
                                cx.refresh_windows();
                            }
                        });
                    }
                },
            ));
        }
        if is_recording {
            // The prompt chip reads as the next slot being captured: plain, so
            // it carries no id, no hover listener, and no remove control.
            chips = chips.child(Self::shortcut_chip(
                &strings.preferences_shortcut_recording,
                theme,
            ));
        }

        let record_key = format!("prefs-tab-shortcut-{index}-record");
        let reset_key = format!("prefs-tab-shortcut-{index}-reset");
        let record_debug = format!("preferences-shortcut-record-row-{index}");
        let reset_debug = format!("preferences-shortcut-reset-row-{index}");
        div()
            .debug_selector(move || format!("shortcut-row:{index}"))
            .w_full()
            .min_w(px(0.0))
            .min_h(px(42.0))
            .px(px(10.0))
            .py(px(6.0))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .rounded(px(d.menu_item_radius))
            .bg(c.dialog_surface)
            .child(
                div()
                    .w(px(180.0))
                    .min_w(px(0.0))
                    .flex_shrink_0()
                    .text_size(px(t.dialog_body_size))
                    .text_color(c.dialog_body)
                    .debug_selector(move || format!("shortcut-command-label:{index}"))
                    .child(label),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .flex_wrap()
                    .child(chips),
            )
            .child(
                div()
                    .flex()
                    .flex_shrink_0()
                    .gap(px(6.0))
                    .child(
                        self.tab_target(
                            &record_key,
                            window,
                            theme,
                            Self::shortcut_action_button(
                                ("preferences-shortcut-record", definition.command as u32),
                                record_debug,
                                strings.preferences_shortcut_record.clone(),
                                theme,
                                move |this, event, window, cx| {
                                    this.begin_recording_shortcut(command, event, window, cx)
                                },
                                cx,
                            ),
                        ),
                    )
                    .child(
                        self.tab_target(
                            &reset_key,
                            window,
                            theme,
                            Self::shortcut_action_button(
                                ("preferences-shortcut-reset", definition.command as u32),
                                reset_debug,
                                strings.preferences_shortcut_reset.clone(),
                                theme,
                                move |this, event, window, cx| {
                                    this.reset_shortcut(command, event, window, cx)
                                },
                                cx,
                            ),
                        ),
                    ),
            )
    }

    /// The shortcut catalog in the exact order the shortcuts page renders its
    /// rows: grouped by category, in category order. Row indices painted by
    /// `render_shortcuts_page` (and named by `shortcut-row:{index}`,
    /// `prefs-tab-shortcut-{index}-*`) index into this list.
    fn ordered_shortcut_definitions() -> Vec<ShortcutDefinition> {
        const CATEGORY_ORDER: [ShortcutCategory; 6] = [
            ShortcutCategory::File,
            ShortcutCategory::Edit,
            ShortcutCategory::Navigation,
            ShortcutCategory::Formatting,
            ShortcutCategory::Block,
            ShortcutCategory::Other,
        ];
        let definitions = shortcut_definitions();
        CATEGORY_ORDER
            .iter()
            .flat_map(|category| {
                definitions
                    .iter()
                    .copied()
                    .filter(move |definition| definition.category == *category)
            })
            .collect()
    }

    /// Renders categorized shortcut rows and the current validation error.
    fn render_shortcuts_page(
        &self,
        theme: &Theme,
        strings: &crate::i18n::I18nStrings,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let c = &theme.colors;
        let d = &theme.dimensions;
        let t = &theme.typography;
        let mut content = div().w_full().min_w(px(0.0)).flex().flex_col().gap(px(18.0));

        let categories = [
            ShortcutCategory::File,
            ShortcutCategory::Edit,
            ShortcutCategory::Navigation,
            ShortcutCategory::Formatting,
            ShortcutCategory::Block,
            ShortcutCategory::Other,
        ];

        let mut shortcut_idx = 0;
        for category in categories {
            let mut group = div().w_full().flex().flex_col().gap(px(8.0)).child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .child(
                        div()
                            .text_size(px(t.dialog_body_size))
                            .font_weight(t.dialog_button_weight.to_font_weight())
                            .text_color(c.dialog_title)
                            .child(Self::shortcut_category_label(category, strings)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .h(px(d.dialog_border_width.max(1.0)))
                            .bg(c.dialog_border),
                    ),
            );
            for definition in shortcut_definitions()
                .iter()
                .copied()
                .filter(|definition| definition.category == category)
            {
                let row = self.render_shortcut_row(
                    shortcut_idx,
                    definition,
                    theme,
                    strings,
                    window,
                    cx,
                );
                group = group.child(row);
                shortcut_idx += 1;
            }
            content = content.child(group);
        }

        // The scroller measures its content size from its direct children, so
        // the page is a plain full-width column: no extra wrapper divs and no
        // centering, which would otherwise let the column lay out at
        // max-content and overflow horizontally.
        let mut page = div()
            .w_full()
            .min_w(px(0.0))
            .flex()
            .flex_col()
            .gap(px(8.0));
        if let Some(error) = &self.shortcut_error {
            page = page.child(
                div()
                    .w_full()
                    .flex_shrink_0()
                    .text_size(px(t.dialog_body_size))
                    .text_color(c.dialog_danger_button_bg)
                    .child(error.clone()),
            );
        }
        page.child(content)
    }

    /// Uses the existing controlled switch for the opt-in download setting.
    fn render_settings_page(
        &self,
        theme: &Theme,
        strings: &crate::i18n::I18nStrings,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(16.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .text_size(px(theme.typography.dialog_body_size))
                            .text_color(theme.colors.dialog_body)
                            .child(strings.preferences_updates_auto_download.clone()),
                    )
                    .child(
                        self.tab_target(
                            "prefs-tab-auto-updates",
                            window,
                            theme,
                            Switch::new("preferences-auto-download-updates")
                                .checked(self.auto_download_updates)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.toggle_auto_download_updates(window, cx)
                                })),
                        ),
                    ),
            )
            .child(
                div()
                    .text_size(px(theme.typography.dialog_body_size))
                    .text_color(theme.colors.dialog_muted)
                    .child(strings.preferences_updates_auto_download_hint.clone()),
            )
            .child({
                let enabled = self.file_associations.can_associate();
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(16.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .text_size(px(theme.typography.dialog_body_size))
                            .text_color(theme.colors.dialog_body)
                            .child(strings.preferences_file_associations.clone()),
                    )
                    .child(
                        self.tab_target("prefs-tab-associate", window, theme,
                            div()
                                .id("preferences-associate-formats")
                                .h(px(theme.dimensions.dialog_button_height))
                                .px(px(theme.dimensions.dialog_button_padding_x))
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px((theme.dimensions.dialog_radius - 4.0).max(0.0)))
                                .border(px(theme.dimensions.dialog_border_width))
                                .border_color(theme.colors.dialog_border)
                                .bg(theme.colors.dialog_secondary_button_bg)
                                .text_size(px(theme.typography.dialog_button_size))
                                .font_weight(theme.typography.dialog_button_weight.to_font_weight())
                                .text_color(if enabled {
                                    theme.colors.dialog_secondary_button_text
                                } else {
                                    theme.colors.dialog_muted
                                })
                                .when(enabled, |button| {
                                    button
                                        .cursor_pointer()
                                        .hover(|style| {
                                            style.bg(theme.colors.dialog_secondary_button_hover)
                                        })
                                        .on_click(cx.listener(Self::associate_file_formats))
                                })
                                .child(strings.preferences_associate_formats.clone()),
                        ),
                    )
            })
            .children(
                match &self.file_associations {
                    FileAssociationStatus::Checking | FileAssociationStatus::Associating => {
                        Some(strings.preferences_file_associations_checking.clone())
                    }
                    FileAssociationStatus::Associated => {
                        Some(strings.preferences_file_associations_associated.clone())
                    }
                    FileAssociationStatus::NeedsConfirmation => {
                        Some(strings.preferences_file_associations_pending.clone())
                    }
                    FileAssociationStatus::Failed(error) => Some(error.clone()),
                    FileAssociationStatus::NotAssociated => None,
                }
                .map(|message| {
                    div()
                        .text_size(px(theme.typography.dialog_body_size))
                        .text_color(theme.colors.dialog_muted)
                        .child(message)
                }),
            )
    }

    /// Renders the sidebar visibility switches.
    fn render_sidebar_page(
        &self,
        theme: &Theme,
        strings: &crate::i18n::I18nStrings,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let c = &theme.colors;
        let t = &theme.typography;

        let switch_row = |key: &str,
                          label: &str,
                          checked: bool,
                          on_click: fn(&mut Self, &ClickEvent, &mut Window, &mut Context<Self>),
                          cx: &mut Context<Self>| {
            SwitchRow::new(
                SharedString::from(label.to_string()),
                checked,
                self.tab_handle(key),
            )
            .label_style(px(t.dialog_body_size), c.dialog_body)
            .on_toggle(cx.listener(on_click))
        };

        let items = div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(self.tab_target(
                "prefs-tab-sidebar-files-visible",
                window,
                theme,
                switch_row(
                    "prefs-tab-sidebar-files-visible",
                    &strings.preferences_sidebar_files_visible,
                    self.files_visible,
                    |this, _, window, cx| this.toggle_files_visible(window, cx),
                    cx,
                ),
            ))
            .child(self.tab_target(
                "prefs-tab-sidebar-outline-visible",
                window,
                theme,
                switch_row(
                    "prefs-tab-sidebar-outline-visible",
                    &strings.preferences_sidebar_outline_visible,
                    self.outline_visible,
                    |this, _, window, cx| this.toggle_outline_visible(window, cx),
                    cx,
                ),
            ));

        div()
            .w_full()
            .flex_1()
            .min_h(px(0.0))
            .flex()
            .items_center()
            .justify_center()
            .child(items)
    }

    /// Renders the draft status bar and built-in item visibility switches.
    fn render_status_bar_page(
        &self,
        theme: &Theme,
        strings: &crate::i18n::I18nStrings,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let switch_row = |label: &str,
                          checked: bool,
                          on_click: fn(&mut Self, &ClickEvent, &mut Window, &mut Context<Self>),
                          cx: &mut Context<Self>| {
            Self::preference_row(
                &format!("status-bar:{label}"),
                label,
                Switch::new(ElementId::Name(
                    format!("preferences-toggle-{}", label).into(),
                ))
                .checked(checked)
                .on_click(cx.listener(on_click)),
                theme,
                PREFERENCE_ROW_WIDTH,
                &self.preference_row_children,
            )
        };

        let items = div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(self.tab_target(
                "prefs-tab-statusbar-enabled",
                window,
                theme,
                switch_row(
                    &strings.preferences_status_bar_enabled,
                    self.status_bar_enabled,
                    |this, _, window, cx| this.toggle_status_bar_enabled(window, cx),
                    cx,
                ),
            ))
            .child(self.tab_target(
                "prefs-tab-statusbar-word-count",
                window,
                theme,
                switch_row(
                    &strings.preferences_status_bar_show_word_count,
                    self.status_bar_show_word_count,
                    |this, _, window, cx| this.toggle_status_bar_show_word_count(window, cx),
                    cx,
                ),
            ))
            .child(self.tab_target(
                "prefs-tab-statusbar-cursor-position",
                window,
                theme,
                switch_row(
                    &strings.preferences_status_bar_show_cursor_position,
                    self.status_bar_show_cursor_position,
                    |this, _, window, cx| this.toggle_status_bar_show_cursor_position(window, cx),
                    cx,
                ),
            ))
            .child(self.tab_target(
                "prefs-tab-statusbar-sidebar-toggle",
                window,
                theme,
                switch_row(
                    &strings.preferences_status_bar_show_sidebar_toggle,
                    self.status_bar_show_sidebar_toggle,
                    |this, _, window, cx| this.toggle_status_bar_show_sidebar_toggle(window, cx),
                    cx,
                ),
            ))
            .child(self.tab_target(
                "prefs-tab-statusbar-mode-switch",
                window,
                theme,
                switch_row(
                    &strings.preferences_status_bar_show_mode_switch,
                    self.status_bar_show_mode_switch,
                    |this, _, window, cx| this.toggle_status_bar_show_mode_switch(window, cx),
                    cx,
                ),
            ));

        div()
            .w_full()
            .flex_1()
            .min_h(px(0.0))
            .flex()
            .items_center()
            .justify_center()
            .child(items)
    }
}

/// Minimal hover tooltip for a shortcut chip's remove control.
///
/// gpui only accepts an `AnyView` tooltip, so the control's localized label
/// and its resolved colours are baked in when the chip is built instead of
/// looking up the theme at hover time.
struct ShortcutRemoveTooltip {
    label: SharedString,
    bg: Hsla,
    fg: Hsla,
    border: Hsla,
}

impl Render for ShortcutRemoveTooltip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(px(6.0))
            .py(px(3.0))
            .rounded(px(4.0))
            .bg(self.bg)
            .border(px(1.0))
            .border_color(self.border)
            .text_color(self.fg)
            .child(self.label.clone())
    }
}

impl Render for PreferencesWindow {
    /// Renders navigation, the active page, and draft-aware save/cancel controls.
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<ThemeManager>().current().clone();
        let strings = cx.global::<I18nManager>().strings().clone();
        let c = &theme.colors;
        let d = &theme.dimensions;
        let t = &theme.typography;
        let can_save = self.has_unsaved_changes();
        let window_title =
            SharedString::from(format!("Velotype - {}", strings.preferences_window_title));
        window.set_window_title(window_title.as_ref());
        // Rebuilt below by each visible tab target during prepaint.
        self.tab_stops.borrow_mut().clear();
        self.preference_row_children.borrow_mut().clear();
        // Reconcile the hovered chip against the live pointer before painting,
        // so a hover-end GPUI swallowed (keyboard input suppresses hover in the
        // hit-testing modality) cannot latch the remove control on: the
        // recorded bounds describe the previous frame, so if the pointer has
        // since left them the chip is no longer hovered and this frame paints
        // it hidden. Leaving the Shortcuts page drops the latch outright.
        if self.nav == PreferencesNav::Shortcuts {
            if let Some(key) = self.hovered_shortcut_chip {
                let pointer = window.mouse_position();
                let still_inside = self
                    .shortcut_chip_bounds
                    .borrow()
                    .get(&key)
                    .is_some_and(|bounds| bounds.contains(&pointer));
                if !still_inside {
                    self.hovered_shortcut_chip = None;
                }
            }
        } else {
            self.hovered_shortcut_chip = None;
        }
        // Rebuilt below by each chip's prepaint, so stale bounds from removed
        // chips or a previously shown page can never re-validate a stale latch.
        self.shortcut_chip_bounds.borrow_mut().clear();
        let titlebar_height = custom_titlebar_height(window, d);

        let nav_list_focused = self.focus_handle.is_focused(window);

        let content = div()
            .size_full()
            .pt(px(titlebar_height))
            .flex()
            .key_context("Preferences")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::handle_key_down))
            .on_action(cx.listener(Self::on_save_document))
            .bg(c.editor_background)
            .text_color(c.dialog_body)
            .font(FontSettings::ui_font(cx))
            .child(
                div()
                    .w(relative(0.3))
                    .h_full()
                    .pr(px(20.0))
                    .flex()
                    .items_center()
                    .justify_end()
                    .border_r(px(d.dialog_border_width))
                    .border_color(c.dialog_border)
                    .child({
                        let nav_bounds = self.nav_list_bounds.clone();
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            .on_children_prepainted(move |child_bounds, _window, _cx| {
                                if let Some(child) = child_bounds.first() {
                                    *nav_bounds.borrow_mut() = Some(*child);
                                }
                            })
                            .child(self.nav_button(
                                "preferences-nav-settings",
                                strings.preferences_nav_settings.clone(),
                                self.nav == PreferencesNav::Settings,
                                nav_list_focused,
                                &theme,
                                Self::set_nav_settings,
                                cx,
                            ))
                            .child(self.nav_button(
                                "preferences-nav-file",
                                strings.preferences_nav_file.clone(),
                                self.nav == PreferencesNav::File,
                                nav_list_focused,
                                &theme,
                                Self::set_nav_file,
                                cx,
                            ))
                            .child(self.nav_button(
                                "preferences-nav-theme",
                                strings.preferences_nav_theme.clone(),
                                self.nav == PreferencesNav::Theme,
                                nav_list_focused,
                                &theme,
                                Self::set_nav_theme,
                                cx,
                            ))
                            .child(self.nav_button(
                                "preferences-nav-image",
                                strings.preferences_nav_image.clone(),
                                self.nav == PreferencesNav::Image,
                                nav_list_focused,
                                &theme,
                                Self::set_nav_image,
                                cx,
                            ))
                            .child(self.nav_button(
                                "preferences-nav-editor",
                                strings.preferences_nav_editor.clone(),
                                self.nav == PreferencesNav::Editor,
                                nav_list_focused,
                                &theme,
                                Self::set_nav_editor,
                                cx,
                            ))
                            .child(self.nav_button(
                                "preferences-nav-sidebar",
                                strings.preferences_nav_sidebar.clone(),
                                self.nav == PreferencesNav::Sidebar,
                                nav_list_focused,
                                &theme,
                                Self::set_nav_sidebar,
                                cx,
                            ))
                            .child(self.nav_button(
                                "preferences-nav-shortcuts",
                                strings.preferences_nav_shortcuts.clone(),
                                self.nav == PreferencesNav::Shortcuts,
                                nav_list_focused,
                                &theme,
                                Self::set_nav_shortcuts,
                                cx,
                            ))
                            .child(self.nav_button(
                                "preferences-nav-status-bar",
                                strings.preferences_nav_status_bar.clone(),
                                self.nav == PreferencesNav::StatusBar,
                                nav_list_focused,
                                &theme,
                                Self::set_nav_status_bar,
                                cx,
                            ))
                    }),
            )
            .child(
                div()
                    .w(relative(0.7))
                    .h_full()
                    .p(px(d.dialog_padding))
                    .flex()
                    .flex_col()
                    .gap(px(d.dialog_gap))
                    .child(
                        div()
                            .w_full()
                            .flex_1()
                            .min_h(px(0.0))
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(px(d.dialog_gap * 1.5))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(t.dialog_title_size))
                                    .font_weight(t.dialog_title_weight.to_font_weight())
                                    .text_color(c.dialog_title)
                                    .child(match self.nav {
                                        PreferencesNav::Settings => {
                                            strings.preferences_nav_settings.clone()
                                        }
                                        PreferencesNav::File => {
                                            strings.preferences_nav_file.clone()
                                        }
                                        PreferencesNav::Theme => {
                                            strings.preferences_nav_theme.clone()
                                        }
                                        PreferencesNav::Image => {
                                            strings.preferences_nav_image.clone()
                                        }
                                        PreferencesNav::Editor => {
                                            strings.preferences_nav_editor.clone()
                                        }
                                        PreferencesNav::Sidebar => {
                                            strings.preferences_sidebar_title.clone()
                                        }
                                        PreferencesNav::Shortcuts => {
                                            strings.preferences_nav_shortcuts.clone()
                                        }
                                        PreferencesNav::StatusBar => {
                                            strings.preferences_nav_status_bar.clone()
                                        }
                                    }),
                            )
                            .child(self.scroll_region(ScrollRegion::Page(self.nav), |this| {
                                match this.nav {
                                    PreferencesNav::Settings => {
                                        this.render_settings_page(&theme, &strings, window, cx)
                                    }
                                    PreferencesNav::File => div()
                                        .flex()
                                        .flex_col()
                                        .items_center()
                                        .gap(px(20.0))
                                        .child(this.render_startup_page(
                                            &theme,
                                            &strings,
                                            window,
                                            cx,
                                        ))
                                        .child(this.render_foreground_page(
                                            &theme,
                                            &strings,
                                            window,
                                            cx,
                                        ))
                                        .child(this.render_single_instance_page(
                                            &theme,
                                            &strings,
                                            window,
                                            cx,
                                        )),
                                    PreferencesNav::Theme => {
                                        this.render_theme_page(&theme, &strings, window, cx)
                                    }
                                    PreferencesNav::Image => div()
                                        .w_full()
                                        .flex()
                                        .flex_col()
                                        .child(
                                            div()
                                                .w_full()
                                                .flex_shrink_0()
                                                .min_h(relative(1.0))
                                                .flex()
                                                .flex_col()
                                                .items_center()
                                                .justify_center()
                                                .child(this.render_image_page(
                                                    &theme,
                                                    &strings,
                                                    window,
                                                    cx,
                                                )),
                                        ),
                                    PreferencesNav::Editor => div()
                                        .w_full()
                                        .h_full()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(this.render_editor_page(
                                            &theme,
                                            &strings,
                                            window,
                                            cx,
                                        )),
                                    PreferencesNav::Sidebar => {
                                        this.render_sidebar_page(&theme, &strings, window, cx)
                                    }
                                    PreferencesNav::Shortcuts => {
                                        this.render_shortcuts_page(&theme, &strings, window, cx)
                                    }
                                    PreferencesNav::StatusBar => div()
                                        .w_full()
                                        .h_full()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(this.render_status_bar_page(
                                            &theme,
                                            &strings,
                                            window,
                                            cx,
                                        )),
                                }
                            })),
                    )
                    .child(
                        div()
                            .w_full()
                            .flex_shrink_0()
                            .flex()
                            .justify_end()
                            .gap(px(d.dialog_button_gap))
                            .child(
                                div()
                                    .id("preferences-cancel")
                                    .h(px(d.dialog_button_height))
                                    .px(px(d.dialog_button_padding_x))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px((d.dialog_radius - 4.0).max(0.0)))
                                    .border(px(d.dialog_border_width))
                                    .border_color(c.dialog_border)
                                    .bg(c.dialog_secondary_button_bg)
                                    .hover(|this| this.bg(c.dialog_secondary_button_hover))
                                    .cursor_pointer()
                                    .text_size(px(t.dialog_button_size))
                                    .font_weight(t.dialog_button_weight.to_font_weight())
                                    .text_color(c.dialog_secondary_button_text)
                                    .child(strings.preferences_cancel.clone())
                                    .on_click(cx.listener(Self::cancel)),
                            )
                            .child(
                                div()
                                    .id("preferences-save")
                                    .h(px(d.dialog_button_height))
                                    .px(px(d.dialog_button_padding_x))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px((d.dialog_radius - 4.0).max(0.0)))
                                    .border(px(if can_save { 0.0 } else { d.dialog_border_width }))
                                    .border_color(c.dialog_border)
                                    .bg(if can_save {
                                        c.dialog_primary_button_bg
                                    } else {
                                        c.dialog_secondary_button_bg
                                    })
                                    .hover(move |this| {
                                        if can_save {
                                            this.bg(c.dialog_primary_button_hover)
                                        } else {
                                            this.bg(c.dialog_secondary_button_bg)
                                        }
                                    })
                                    .when(can_save, |this| this.cursor_pointer())
                                    .text_size(px(t.dialog_button_size))
                                    .font_weight(t.dialog_button_weight.to_font_weight())
                                    .text_color(if can_save {
                                        c.dialog_primary_button_text
                                    } else {
                                        c.dialog_secondary_button_text
                                    })
                                    .child(strings.preferences_save.clone())
                                    .on_click(cx.listener(Self::save)),
                            ),
                    ),
            );

        let root = div()
            .size_full()
            .relative()
            .bg(c.editor_background)
            .font(FontSettings::ui_font(cx))
            .child(content)
            .when_some(
                self.render_dropdown_overlay(&theme, &strings, window, cx),
                |this, overlay| this.child(overlay),
            );

        if let Some(titlebar) = render_custom_titlebar(
            "preferences-titlebar",
            window_title,
            &theme,
            window,
            cx,
            Self::on_titlebar_close,
        ) {
            root.child(titlebar)
        } else {
            root
        }
    }
}

/// Opens a preferences draft and installs the input filter before activation and focus.
/// Panics if the window cannot be opened or its initial update fails.
fn open_preferences_window_with_state(
    cx: &mut App,
    preferences: AppPreferences,
    theme_options: Vec<ThemeCatalogEntry>,
    title: String,
) -> WindowHandle<PreferencesWindow> {
    let bounds = Bounds::centered(None, gpui::size(px(720.0), px(480.0)), cx);
    let window_title = SharedString::from(format!("Velotype - {title}"));
    let handle = cx
        .open_window(
            crate::window_chrome::velotype_window_options(window_title, bounds),
            move |_window, cx| {
                cx.new(move |cx| PreferencesWindow::new(preferences, theme_options, cx))
            },
        )
        .expect("preferences window should open");

    handle
        .update(cx, |preferences, window, cx| {
            crate::ime::install_window_input_filter(window);
            window.activate_window();
            preferences.focus_handle.focus(window, cx);
            cx.observe_window_activation(window, |preferences, window, cx| {
                if window.is_window_active() {
                    preferences.update_file_associations(false, window, cx);
                }
            })
            .detach();
            preferences.update_file_associations(false, window, cx);
        })
        .expect("newly opened preferences window should be updateable");

    bind_preferences_keys(cx);
    crate::components::single_line_input::install_keybindings(cx);

    handle
}

/// Reserves the keys the preferences window itself needs before any global
/// user keybinding can swallow them.
///
/// GPUI dispatches keymap bindings before an element's `on_key_down` listener
/// runs, and a binding whose action is handled consumes the keystroke even
/// while the preferences window is focused. The persisted user overrides are
/// installed globally (no context) by `install_keybindings`, so a remapped
/// bare arrow key would otherwise eat nav before the window's listener sees
/// it. Binding these keys to `NoAction` under the `"Preferences"` key context
/// outranks the global bindings and keeps the keys for the window's own
/// navigation and shortcut recorder. This must run after every
/// `install_keybindings` call: `bind_keys` appends, and a later global install
/// would re-shadow the reserved keys.
fn bind_preferences_keys(cx: &mut App) {
    let reserved = [
        "tab",
        "shift-tab",
        "left",
        "right",
        "up",
        "down",
        "space",
        "enter",
        "escape",
        "cmd-s",
        "ctrl-s",
    ];
    cx.bind_keys(
        reserved
            .into_iter()
            .map(|key| KeyBinding::new(key, gpui::NoAction, Some("Preferences")))
            .collect::<Vec<_>>(),
    );
}

/// Opens a new preferences window using persisted settings and current global catalogs.
pub(crate) fn open_preferences_window(cx: &mut App) -> WindowHandle<PreferencesWindow> {
    let preferences = match read_app_preferences() {
        Ok(preferences) => preferences,
        Err(err) => {
            eprintln!("failed to read app preferences: {err}");
            AppPreferences::default()
        }
    };
    let theme_options = cx.global::<ThemeManager>().available_themes().to_vec();
    let title = cx
        .global::<I18nManager>()
        .strings()
        .preferences_window_title
        .clone();
    open_preferences_window_with_state(cx, preferences, theme_options, title)
}

#[cfg(test)]
mod tests {
    use super::{
        AppPreferences, DEFAULT_PICGO_SERVER_URL, EditorSettings, ImagePasteBehavior,
        IMAGE_CONTROL_MAX_WIDTH, IMAGE_CONTROL_MIN_WIDTH, IMAGE_ROW_GAP,
        IMAGE_SWITCH_WIDTH, IMAGE_TRIGGER_CARET_WIDTH, IMAGE_TRIGGER_GAP,
        IMAGE_TRIGGER_PADDING_X, IMAGE_PASTE_OPTIONS, PreferencesNav, PreferencesWindow,
        ScrollRegion, SearchPreferences, StartupOpenPreference, StatusBarPreferences,
        WorkspacePreferences, bind_preferences_keys,
        load_or_create_app_preferences_with_dirs_and_locales, open_preferences_window_with_state,
        shortcut_remove_tab_limit, SHORTCUT_REMOVE_DEBUG_PREFIX,
        read_app_preferences_with_dirs, save_app_preferences_with_dirs,
        save_preferences_from_window_with_dirs, dropdown_panel_placement, focus_ring_color,
        nav_border_color, page_scroll_id, reveal_scroll_offset, DROPDOWN_PANEL_GAP, Bounds,
        Pixels, Point, px, Size,
    };
    use crate::components::SaveDocument;
    use crate::components::append_shortcut_key;
    use crate::config::VelotypeConfigDirs;
    use crate::fonts::{FontPreferences, FontSettings};
    use crate::i18n::I18nManager;
    use crate::theme::{ThemeCatalogEntry, ThemeManager};
    use gpui::{AppContext, ClickEvent, Hsla, KeyBinding, Keystroke, Modifiers, TestAppContext, WindowHandle, rgba};
    use std::collections::BTreeMap;

    /// Returns whether a GPUI key binding invokes the concrete `SaveDocument`
    /// action.
    ///
    /// `Action::name()` reports the Rust type name ("SaveDocument") while the
    /// persisted config id is the snake_case "save_document"; comparing those
    /// two never detects a real binding. `Action::partial_eq` compares the
    /// concrete action type, which is what the keymap itself routes on.
    fn binds_save_document(binding: &KeyBinding) -> bool {
        gpui::Action::partial_eq(binding.action(), &SaveDocument)
    }

    /// Returns whether `keystroke` would dispatch the concrete `SaveDocument`
    /// action through the app's live keymap.
    ///
    /// This reads the keymap `install_keybindings` writes into directly, so
    /// freshly installed bindings take effect without a redraw or refresh.
    fn keystroke_dispatches_save_document(cx: &mut TestAppContext, keystroke: &str) -> bool {
        let parsed = Keystroke::parse(keystroke).expect("keystroke should parse");
        cx.update(|cx| {
            cx.key_bindings()
                .borrow()
                .bindings()
                .any(|binding| {
                    binding
                        .match_keystrokes(&[parsed.clone()])
                        .is_some_and(|pending| !pending)
                        && binds_save_document(binding)
                })
        })
    }

    /// Returns whether `keystroke` would dispatch the concrete `OpenPreferences`
    /// action through the app's live keymap.
    fn keystroke_dispatches_open_preferences(cx: &mut TestAppContext, keystroke: &str) -> bool {
        let parsed = Keystroke::parse(keystroke).expect("keystroke should parse");
        cx.update(|cx| {
            cx.key_bindings()
                .borrow()
                .bindings()
                .any(|binding| {
                    binding
                        .match_keystrokes(&[parsed.clone()])
                        .is_some_and(|pending| !pending)
                        && gpui::Action::partial_eq(
                            binding.action(),
                            &crate::components::OpenPreferences,
                        )
                })
        })
    }

    fn redraw_preferences(cx: &mut TestAppContext, window: WindowHandle<PreferencesWindow>) {
        cx.update_window(window.into(), |_, window, cx| {
            window.draw(cx).clear(cx);
        })
        .expect("preferences window should be drawn");
        cx.run_until_parked();
    }

    fn focused_key(
        cx: &mut TestAppContext,
        window: WindowHandle<PreferencesWindow>,
        keys: &[&str],
    ) -> Option<String> {
        window
            .update(cx, |view, window, _cx| {
                keys.iter()
                    .find(|key| {
                        view.tab_handle(key)
                            .is_some_and(|handle| handle.is_focused(window))
                    })
                    .map(|key| key.to_string())
            })
            .expect("preferences window should be updateable")
    }

    #[gpui::test]
    async fn f1_preferences_up_down_wraps_categories(cx: &mut TestAppContext) {
        init_preferences_test_app(cx);
        let window = cx.update(|cx| {
            open_preferences_window_with_state(
                cx,
                AppPreferences::default(),
                default_theme_options(),
                "Preferences".into(),
            )
        });
        cx.run_until_parked();

        let nav = |cx: &mut TestAppContext| {
            window
                .read_with(cx, |view, _| view.nav)
                .expect("preferences window should be readable")
        };
        assert_eq!(nav(cx), PreferencesNav::Settings);

        cx.dispatch_keystroke(window.into(), Keystroke::parse("up").unwrap());
        cx.run_until_parked();
        assert_eq!(nav(cx), PreferencesNav::StatusBar);

        cx.dispatch_keystroke(window.into(), Keystroke::parse("down").unwrap());
        cx.run_until_parked();
        assert_eq!(nav(cx), PreferencesNav::Settings);

        cx.dispatch_keystroke(window.into(), Keystroke::parse("down").unwrap());
        cx.run_until_parked();
        assert_eq!(nav(cx), PreferencesNav::File);

        redraw_preferences(cx, window);
    }

    #[gpui::test]
    async fn f2_preferences_up_down_single_step(cx: &mut TestAppContext) {
        init_preferences_test_app(cx);
        let window = cx.update(|cx| {
            open_preferences_window_with_state(
                cx,
                AppPreferences::default(),
                default_theme_options(),
                "Preferences".into(),
            )
        });
        cx.run_until_parked();

        let nav = |cx: &mut TestAppContext| {
            window
                .read_with(cx, |view, _| view.nav)
                .expect("preferences window should be readable")
        };
        assert_eq!(nav(cx), PreferencesNav::Settings);

        let nav_order = PreferencesWindow::nav_order();
        for step in 1..=nav_order.len() {
            cx.dispatch_keystroke(window.into(), Keystroke::parse("down").unwrap());
            cx.run_until_parked();
            assert_eq!(nav(cx), nav_order[step % nav_order.len()]);
        }

        for step in 1..=nav_order.len() {
            cx.dispatch_keystroke(window.into(), Keystroke::parse("up").unwrap());
            cx.run_until_parked();
            assert_eq!(nav(cx), nav_order[(nav_order.len() - step) % nav_order.len()]);
        }

        redraw_preferences(cx, window);
    }

    #[gpui::test]
    async fn f3_preferences_tab_enters_page_and_cycles(cx: &mut TestAppContext) {
        const SETTINGS: [&str; 2] = ["prefs-tab-auto-updates", "prefs-tab-associate"];
        const EDITOR: [&str; 3] = [
            "prefs-tab-editor-reveal-source-on-focus",
            "prefs-tab-editor-show-table-headers",
            "prefs-tab-editor-tables-as-markdown",
        ];

        init_preferences_test_app(cx);
        let window = cx.update(|cx| {
            open_preferences_window_with_state(
                cx,
                AppPreferences::default(),
                default_theme_options(),
                "Preferences".into(),
            )
        });
        cx.run_until_parked();
        redraw_preferences(cx, window);

        for index in 0..SETTINGS.len() {
            cx.dispatch_keystroke(window.into(), Keystroke::parse("tab").unwrap());
            cx.run_until_parked();
            assert_eq!(focused_key(cx, window, &SETTINGS).as_deref(), Some(SETTINGS[index]));
            redraw_preferences(cx, window);
        }

        cx.dispatch_keystroke(window.into(), Keystroke::parse("tab").unwrap());
        cx.run_until_parked();
        assert_eq!(focused_key(cx, window, &SETTINGS).as_deref(), Some(SETTINGS[0]));

        window
            .update(cx, |view, window, cx| window.focus(&view.focus_handle, cx))
            .expect("preferences window should be updateable");
        for _ in 0..4 {
            cx.dispatch_keystroke(window.into(), Keystroke::parse("down").unwrap());
            cx.run_until_parked();
        }
        assert_eq!(
            window
                .read_with(cx, |view, _| view.nav)
                .expect("preferences window should be readable"),
            PreferencesNav::Editor
        );
        redraw_preferences(cx, window);

        for index in 0..EDITOR.len() {
            cx.dispatch_keystroke(window.into(), Keystroke::parse("tab").unwrap());
            cx.run_until_parked();
            assert_eq!(focused_key(cx, window, &EDITOR).as_deref(), Some(EDITOR[index]));
            redraw_preferences(cx, window);
        }

        cx.dispatch_keystroke(window.into(), Keystroke::parse("tab").unwrap());
        cx.run_until_parked();
        assert_eq!(focused_key(cx, window, &EDITOR).as_deref(), Some(EDITOR[0]));
        redraw_preferences(cx, window);
    }

    #[gpui::test]
    async fn sidebar_visibility_save_updates_editor_settings(cx: &mut TestAppContext) {
        init_preferences_test_app(cx);

        let handle = cx.update(|cx| {
            open_preferences_window_with_state(
                cx,
                AppPreferences::default(),
                default_theme_options(),
                "Preferences".into(),
            )
        });
        cx.run_until_parked();

        handle
            .update(cx, |preferences, window, cx| {
                let mut saved = AppPreferences::default();
                saved.workspace.files_visible = false;
                saved.workspace.outline_visible = false;
                preferences.apply_saved_preferences(saved, window, cx);
            })
            .expect("preferences window should be updateable");
        cx.run_until_parked();

        let workspace = cx.update(|cx| EditorSettings::workspace_preferences(cx));
        assert!(!workspace.files_visible);
        assert!(!workspace.outline_visible);
    }

    #[gpui::test]
    async fn f4_preferences_shift_tab_reverses_and_wraps(cx: &mut TestAppContext) {
        const SETTINGS: [&str; 2] = ["prefs-tab-auto-updates", "prefs-tab-associate"];

        init_preferences_test_app(cx);
        let window = cx.update(|cx| {
            open_preferences_window_with_state(
                cx,
                AppPreferences::default(),
                default_theme_options(),
                "Preferences".into(),
            )
        });
        cx.run_until_parked();
        redraw_preferences(cx, window);

        window
            .update(cx, |view, window, cx| window.focus(&view.focus_handle, cx))
            .expect("preferences window should be updateable");
        cx.dispatch_keystroke(window.into(), Keystroke::parse("shift-tab").unwrap());
        cx.run_until_parked();
        assert_eq!(
            focused_key(cx, window, &SETTINGS).as_deref(),
            Some(SETTINGS[SETTINGS.len() - 1])
        );
        redraw_preferences(cx, window);

        cx.dispatch_keystroke(window.into(), Keystroke::parse("shift-tab").unwrap());
        cx.run_until_parked();
        assert_eq!(
            focused_key(cx, window, &SETTINGS).as_deref(),
            Some(SETTINGS[SETTINGS.len() - 2])
        );
        redraw_preferences(cx, window);
    }

    #[gpui::test]
    async fn f5_preferences_tab_cycles_editor_and_shortcuts_pages(cx: &mut TestAppContext) {
        const EDITOR: [&str; 2] = [
            "prefs-tab-editor-reveal-source-on-focus",
            "prefs-tab-editor-show-table-headers",
        ];
        const SIDEBAR: [&str; 2] = [
            "prefs-tab-sidebar-files-visible",
            "prefs-tab-sidebar-outline-visible",
        ];
        const SHORTCUTS: [&str; 2] = ["prefs-tab-shortcut-0-record", "prefs-tab-shortcut-0-reset"];
        const STATUS_BAR: [&str; 2] = [
            "prefs-tab-statusbar-enabled",
            "prefs-tab-statusbar-word-count",
        ];

        init_preferences_test_app(cx);
        let window = cx.update(|cx| {
            open_preferences_window_with_state(
                cx,
                AppPreferences::default(),
                default_theme_options(),
                "Preferences".into(),
            )
        });
        cx.run_until_parked();

        let pages: [(usize, [&str; 2]); 4] = [
            (4, EDITOR),
            (1, SIDEBAR),
            (1, SHORTCUTS),
            (1, STATUS_BAR),
        ];
        for (steps, page) in pages {
            window
                .update(cx, |view, window, cx| window.focus(&view.focus_handle, cx))
                .expect("preferences window should be updateable");
            for _ in 0..steps {
                cx.dispatch_keystroke(window.into(), Keystroke::parse("down").unwrap());
                cx.run_until_parked();
            }
            redraw_preferences(cx, window);

            for index in 0..page.len() {
                cx.dispatch_keystroke(window.into(), Keystroke::parse("tab").unwrap());
                cx.run_until_parked();
                assert_eq!(focused_key(cx, window, &page).as_deref(), Some(page[index]));
                redraw_preferences(cx, window);
            }
        }
    }

    #[gpui::test]
    async fn f6_preferences_arrows_ignored_while_dropdown_open(cx: &mut TestAppContext) {
        init_preferences_test_app(cx);
        let window = cx.update(|cx| {
            open_preferences_window_with_state(
                cx,
                AppPreferences::default(),
                default_theme_options(),
                "Preferences".into(),
            )
        });
        cx.run_until_parked();
        redraw_preferences(cx, window);

        let nav = |cx: &mut TestAppContext| {
            window
                .read_with(cx, |view, _| view.nav)
                .expect("preferences window should be readable")
        };
        assert_eq!(nav(cx), PreferencesNav::Settings);
        cx.dispatch_keystroke(window.into(), Keystroke::parse("down").unwrap());
        cx.run_until_parked();
        assert_eq!(nav(cx), PreferencesNav::File);

        window
            .update(cx, |view, _window, cx| {
                view.startup_dropdown_open = true;
                cx.notify();
            })
            .expect("preferences window should be updateable");
        redraw_preferences(cx, window);
        cx.dispatch_keystroke(window.into(), Keystroke::parse("down").unwrap());
        cx.run_until_parked();
        assert_eq!(nav(cx), PreferencesNav::File);

        window
            .update(cx, |view, _window, cx| {
                view.startup_dropdown_open = false;
                cx.notify();
            })
            .expect("preferences window should be updateable");
        redraw_preferences(cx, window);
        cx.dispatch_keystroke(window.into(), Keystroke::parse("down").unwrap());
        cx.run_until_parked();
        assert_eq!(nav(cx), PreferencesNav::Theme);
        redraw_preferences(cx, window);
    }

    #[gpui::test]
    async fn f7_preferences_tab_still_works_while_dropdown_open(cx: &mut TestAppContext) {
        const SETTINGS: [&str; 2] = ["prefs-tab-auto-updates", "prefs-tab-associate"];

        init_preferences_test_app(cx);
        let window = cx.update(|cx| {
            open_preferences_window_with_state(
                cx,
                AppPreferences::default(),
                default_theme_options(),
                "Preferences".into(),
            )
        });
        cx.run_until_parked();
        redraw_preferences(cx, window);

        window
            .update(cx, |view, _window, cx| {
                view.startup_dropdown_open = true;
                cx.notify();
            })
            .expect("preferences window should be updateable");
        redraw_preferences(cx, window);

        cx.dispatch_keystroke(window.into(), Keystroke::parse("tab").unwrap());
        cx.run_until_parked();
        assert_eq!(
            focused_key(cx, window, &SETTINGS).as_deref(),
            Some(SETTINGS[0])
        );
        assert_eq!(
            window
                .read_with(cx, |view, _| view.nav)
                .expect("preferences window should be readable"),
            PreferencesNav::Settings
        );
        redraw_preferences(cx, window);
    }

    #[gpui::test]
    async fn f8_preferences_tab_ignores_platform_modifiers(cx: &mut TestAppContext) {
        const SETTINGS: [&str; 2] = ["prefs-tab-auto-updates", "prefs-tab-associate"];

        init_preferences_test_app(cx);
        let window = cx.update(|cx| {
            open_preferences_window_with_state(
                cx,
                AppPreferences::default(),
                default_theme_options(),
                "Preferences".into(),
            )
        });
        cx.run_until_parked();
        redraw_preferences(cx, window);

        // Tab only navigates when shift is the sole modifier. Ctrl and alt must
        // fall through so platform and app shortcuts keep working.
        for stroke in ["ctrl-tab", "alt-tab"] {
            cx.dispatch_keystroke(window.into(), Keystroke::parse(stroke).unwrap());
            cx.run_until_parked();
            assert!(
                focused_key(cx, window, &SETTINGS).is_none(),
                "{} should not move focus to a tab target",
                stroke
            );
            let root_focused = window
                .update(cx, |view, window, _cx| view.focus_handle.is_focused(window))
                .expect("preferences window should be updateable");
            assert!(root_focused, "{} should leave focus on the page root", stroke);
            redraw_preferences(cx, window);
        }

        assert_eq!(
            window
                .read_with(cx, |view, _| view.nav)
                .expect("preferences window should be readable"),
            PreferencesNav::Settings
        );
    }

    #[gpui::test]
    async fn f9_preferences_tab_during_shortcut_recording_does_not_move_focus(
        cx: &mut TestAppContext,
    ) {
        const SHORTCUTS: [&str; 2] = ["prefs-tab-shortcut-0-record", "prefs-tab-shortcut-0-reset"];

        init_preferences_test_app(cx);
        let window = cx.update(|cx| {
            open_preferences_window_with_state(
                cx,
                AppPreferences::default(),
                default_theme_options(),
                "Preferences".into(),
            )
        });
        cx.run_until_parked();
        redraw_preferences(cx, window);

        for _ in 0..6 {
            cx.dispatch_keystroke(window.into(), Keystroke::parse("down").unwrap());
            cx.run_until_parked();
        }
        redraw_preferences(cx, window);
        assert_eq!(
            window
                .read_with(cx, |view, _| view.nav)
                .expect("preferences window should be readable"),
            PreferencesNav::Shortcuts
        );

        cx.dispatch_keystroke(window.into(), Keystroke::parse("tab").unwrap());
        cx.run_until_parked();
        assert_eq!(
            focused_key(cx, window, &SHORTCUTS).as_deref(),
            Some(SHORTCUTS[0])
        );

        cx.dispatch_keystroke(window.into(), Keystroke::parse("enter").unwrap());
        cx.run_until_parked();
        assert!(
            window
                .read_with(cx, |view, _| view.recording_shortcut.is_some())
                .expect("preferences window should be readable"),
            "enter on a shortcut row should start recording"
        );
        redraw_preferences(cx, window);

        // While recording, the page root owns focus and tab is captured as a
        // candidate shortcut key. A navigated tab would land on SHORTCUTS[0].
        cx.dispatch_keystroke(window.into(), Keystroke::parse("tab").unwrap());
        cx.run_until_parked();
        assert!(focused_key(cx, window, &SHORTCUTS).is_none());
        redraw_preferences(cx, window);

        cx.dispatch_keystroke(window.into(), Keystroke::parse("escape").unwrap());
        cx.run_until_parked();
        assert!(
            window
                .read_with(cx, |view, _| view.recording_shortcut.is_none())
                .expect("preferences window should be readable"),
            "escape should end shortcut recording"
        );
        redraw_preferences(cx, window);
    }

    #[gpui::test]
    async fn f10_preferences_arrows_move_between_settings_widgets(cx: &mut TestAppContext) {
        const SETTINGS: [&str; 2] = ["prefs-tab-auto-updates", "prefs-tab-associate"];

        init_preferences_test_app(cx);
        let window = cx.update(|cx| {
            open_preferences_window_with_state(
                cx,
                AppPreferences::default(),
                default_theme_options(),
                "Preferences".into(),
            )
        });
        cx.run_until_parked();
        redraw_preferences(cx, window);

        let rendered = window
            .read_with(cx, |view, _| view.tab_stops.borrow().len())
            .expect("preferences window should be readable");
        assert!(
            rendered >= SETTINGS.len(),
            "expected laid-out tab bounds, found {rendered}"
        );

        // Right from the category list enters the first widget on the page.
        cx.dispatch_keystroke(window.into(), Keystroke::parse("right").unwrap());
        cx.run_until_parked();
        assert_eq!(
            focused_key(cx, window, &SETTINGS).as_deref(),
            Some(SETTINGS[0])
        );

        // Directional movement stays inside the settings panel.
        cx.dispatch_keystroke(window.into(), Keystroke::parse("down").unwrap());
        cx.run_until_parked();
        assert_eq!(
            focused_key(cx, window, &SETTINGS).as_deref(),
            Some(SETTINGS[1])
        );
        assert_eq!(
            window
                .read_with(cx, |view, _| view.nav)
                .expect("preferences window should be readable"),
            PreferencesNav::Settings,
            "arrows inside the panel must not change the category"
        );

        cx.dispatch_keystroke(window.into(), Keystroke::parse("up").unwrap());
        cx.run_until_parked();
        assert_eq!(
            focused_key(cx, window, &SETTINGS).as_deref(),
            Some(SETTINGS[0])
        );

        // Right at the panel edge holds position instead of wrapping.
        redraw_preferences(cx, window);
        cx.dispatch_keystroke(window.into(), Keystroke::parse("right").unwrap());
        cx.run_until_parked();
        assert_eq!(
            focused_key(cx, window, &SETTINGS).as_deref(),
            Some(SETTINGS[0])
        );
    }

    #[gpui::test]
    async fn f11_preferences_left_returns_to_category_list(cx: &mut TestAppContext) {
        const SETTINGS: [&str; 2] = ["prefs-tab-auto-updates", "prefs-tab-associate"];

        init_preferences_test_app(cx);
        let window = cx.update(|cx| {
            open_preferences_window_with_state(
                cx,
                AppPreferences::default(),
                default_theme_options(),
                "Preferences".into(),
            )
        });
        cx.run_until_parked();
        redraw_preferences(cx, window);

        cx.dispatch_keystroke(window.into(), Keystroke::parse("right").unwrap());
        cx.run_until_parked();
        assert_eq!(
            focused_key(cx, window, &SETTINGS).as_deref(),
            Some(SETTINGS[0])
        );

        // Move to the leftmost widget on the page: the associate row.
        cx.dispatch_keystroke(window.into(), Keystroke::parse("down").unwrap());
        cx.run_until_parked();
        assert_eq!(
            focused_key(cx, window, &SETTINGS).as_deref(),
            Some(SETTINGS[1])
        );

        cx.dispatch_keystroke(window.into(), Keystroke::parse("left").unwrap());
        cx.run_until_parked();
        assert!(focused_key(cx, window, &SETTINGS).is_none());
        assert!(
            window
                .update(cx, |view, window, _cx| view.focus_handle.is_focused(window))
                .expect("preferences window should be updateable"),
            "left past the panel edge should focus the category list"
        );

        // The category list owns the arrows again once it holds focus.
        cx.dispatch_keystroke(window.into(), Keystroke::parse("down").unwrap());
        cx.run_until_parked();
        assert_eq!(
            window
                .read_with(cx, |view, _| view.nav)
                .expect("preferences window should be readable"),
            PreferencesNav::File
        );
    }

    #[gpui::test]
    async fn f12_preferences_theme_page_tabs_through_font_fields(cx: &mut TestAppContext) {
        const THEME_PAGE: [&str; 4] = [
            "prefs-tab-theme",
            "prefs-tab-font-body",
            "prefs-tab-font-code",
            "prefs-tab-font-ui",
        ];

        init_preferences_test_app(cx);
        let window = cx.update(|cx| {
            open_preferences_window_with_state(
                cx,
                AppPreferences::default(),
                default_theme_options(),
                "Preferences".into(),
            )
        });
        cx.run_until_parked();

        // Settings -> File -> Theme: the theme page owns the right-hand panel.
        for _ in 0..2 {
            cx.dispatch_keystroke(window.into(), Keystroke::parse("down").unwrap());
            cx.run_until_parked();
        }
        assert_eq!(
            window
                .read_with(cx, |view, _| view.nav)
                .expect("preferences window should be readable"),
            PreferencesNav::Theme
        );
        redraw_preferences(cx, window);

        // Tab must walk the page: theme dropdown, then the three font fields.
        for key in THEME_PAGE {
            cx.dispatch_keystroke(window.into(), Keystroke::parse("tab").unwrap());
            cx.run_until_parked();
            assert_eq!(
                focused_key(cx, window, &THEME_PAGE).as_deref(),
                Some(key),
                "tab should land on {key}"
            );
            redraw_preferences(cx, window);
        }

        // One more tab wraps back to the first target on the page.
        cx.dispatch_keystroke(window.into(), Keystroke::parse("tab").unwrap());
        cx.run_until_parked();
        assert_eq!(
            focused_key(cx, window, &THEME_PAGE).as_deref(),
            Some(THEME_PAGE[0]),
            "tab should wrap back to the theme dropdown"
        );
    }

    #[gpui::test]
    async fn f13_preferences_clicking_dropdown_focuses_its_target(cx: &mut TestAppContext) {
        const THEME_PAGE: [&str; 4] = [
            "prefs-tab-theme",
            "prefs-tab-font-body",
            "prefs-tab-font-code",
            "prefs-tab-font-ui",
        ];

        init_preferences_test_app(cx);
        let window = cx.update(|cx| {
            open_preferences_window_with_state(
                cx,
                AppPreferences::default(),
                default_theme_options(),
                "Preferences".into(),
            )
        });
        cx.run_until_parked();
        window
            .update(cx, |view, window, cx| window.focus(&view.focus_handle, cx))
            .expect("preferences window should be updateable");
        for _ in 0..2 {
            cx.dispatch_keystroke(window.into(), Keystroke::parse("down").unwrap());
            cx.run_until_parked();
        }
        redraw_preferences(cx, window);

        // Clicking the dropdown must hand focus to it, so arrows/Tab work afterwards.
        window
            .update(cx, |view, window, cx| {
                view.toggle_theme_dropdown(&ClickEvent::default(), window, cx)
            })
            .expect("preferences window should be updateable");
        cx.run_until_parked();

        assert_eq!(
            focused_key(cx, window, &THEME_PAGE).as_deref(),
            Some("prefs-tab-theme"),
            "clicking the theme dropdown should focus it"
        );
        assert!(
            window
                .read_with(cx, |view, _| view.theme_dropdown_open)
                .expect("preferences window should be readable"),
            "clicking the theme dropdown should expand it"
        );
    }

    #[gpui::test]
    async fn f14_preferences_arrow_recovers_from_unpainted_tab(cx: &mut TestAppContext) {
        const THEME_PAGE: [&str; 4] = [
            "prefs-tab-theme",
            "prefs-tab-font-body",
            "prefs-tab-font-code",
            "prefs-tab-font-ui",
        ];

        init_preferences_test_app(cx);
        let window = cx.update(|cx| {
            open_preferences_window_with_state(
                cx,
                AppPreferences::default(),
                default_theme_options(),
                "Preferences".into(),
            )
        });
        cx.run_until_parked();
        for _ in 0..2 {
            cx.dispatch_keystroke(window.into(), Keystroke::parse("down").unwrap());
            cx.run_until_parked();
        }
        redraw_preferences(cx, window);

        // Focus a real theme target, then drop its painted bounds to simulate a
        // target that keyed focus without ever being prepainted.
        window
            .update(cx, |view, window, cx| {
                let handle = view
                    .tab_handle("prefs-tab-theme")
                    .expect("registered tab keys should have handles");
                window.focus(&handle, cx);
            })
            .expect("preferences window should be updateable");
        cx.run_until_parked();
        redraw_preferences(cx, window);
        window
            .update(cx, |view, _, _| {
                view.tab_stops.borrow_mut().remove("prefs-tab-theme");
            })
            .expect("preferences window should be updateable");
        assert_eq!(
            focused_key(cx, window, &["prefs-tab-theme"]).as_deref(),
            Some("prefs-tab-theme")
        );

        // An arrow press must recover onto a target that is actually painted.
        cx.dispatch_keystroke(window.into(), Keystroke::parse("right").unwrap());
        cx.run_until_parked();
        assert_eq!(
            focused_key(cx, window, &THEME_PAGE[1..]).as_deref(),
            Some("prefs-tab-font-body"),
            "arrows should recover onto the first painted theme target"
        );

        // Further arrows must never strand focus again: with font-body at the
        // right edge there is no right-hand neighbour, so focus stays put on a
        // painted target rather than falling off the tab ring.
        redraw_preferences(cx, window);
        cx.dispatch_keystroke(window.into(), Keystroke::parse("right").unwrap());
        cx.run_until_parked();
        let after_recovery = focused_key(cx, window, &THEME_PAGE[1..]);
        assert!(
            after_recovery.is_some(),
            "focus should stay on a painted theme target, got {after_recovery:?}"
        );
    }

    #[gpui::test]
    async fn f15_preferences_arrow_left_recovers_from_unpainted_first_tab(cx: &mut TestAppContext) {
        init_preferences_test_app(cx);
        let window = cx.update(|cx| {
            open_preferences_window_with_state(
                cx,
                AppPreferences::default(),
                default_theme_options(),
                "Preferences".into(),
            )
        });
        cx.run_until_parked();
        for _ in 0..2 {
            cx.dispatch_keystroke(window.into(), Keystroke::parse("down").unwrap());
            cx.run_until_parked();
        }
        redraw_preferences(cx, window);

        window
            .update(cx, |view, window, cx| {
                let handle = view
                    .tab_handle("prefs-tab-theme")
                    .expect("registered tab keys should have handles");
                window.focus(&handle, cx);
            })
            .expect("preferences window should be updateable");
        cx.run_until_parked();
        redraw_preferences(cx, window);
        window
            .update(cx, |view, _, _| {
                view.tab_stops.borrow_mut().remove("prefs-tab-theme");
            })
            .expect("preferences window should be updateable");

        // The first tab key is the one with no left-hand neighbour, so the
        // directional search misses and the fallback must take over rather
        // than leaving focus on a target that is not painted.
        cx.dispatch_keystroke(window.into(), Keystroke::parse("left").unwrap());
        cx.run_until_parked();

        let painted: Vec<String> = window
            .update(cx, |view, _, _| {
                view.tab_stops.borrow().keys().cloned().collect()
            })
            .expect("preferences window should be updateable");
        let painted_keys: Vec<&str> = painted.iter().map(String::as_str).collect();
        let recovered = focused_key(cx, window, &painted_keys);
        assert!(
            recovered.is_some(),
            "a left press from an unpainted first target should recover onto a painted target, got {recovered:?} with painted keys {painted:?}"
        );
    }

    #[gpui::test]
    async fn g1_preferences_down_moves_dropdown_highlight(cx: &mut TestAppContext) {
        init_preferences_test_app(cx);
        let window = cx.update(|cx| {
            open_preferences_window_with_state(
                cx,
                AppPreferences::default(),
                default_theme_options(),
                "Preferences".into(),
            )
        });
        cx.run_until_parked();

        window.update(cx, |view, _, _| {
            view.startup_dropdown_open = true;
            view.reset_dropdown_highlight();
        }).expect("window should be updateable");

        cx.dispatch_keystroke(window.into(), Keystroke::parse("down").unwrap());
        cx.run_until_parked();

        window.read_with(cx, |view, _| {
            assert_eq!(view.dropdown_highlight, 1);
            assert_eq!(view.nav, PreferencesNav::Settings);
            assert_eq!(view.startup_dropdown_open, true);
        }).expect("window should be readable");
    }

    #[gpui::test]
    async fn g2_preferences_dropdown_highlight_wraps(cx: &mut TestAppContext) {
        init_preferences_test_app(cx);
        let window = cx.update(|cx| {
            open_preferences_window_with_state(
                cx,
                AppPreferences::default(),
                default_theme_options(),
                "Preferences".into(),
            )
        });
        cx.run_until_parked();

        window.update(cx, |view, _, _| {
            view.startup_dropdown_open = true;
            view.dropdown_highlight = 0;
        }).expect("window should be updateable");

        cx.dispatch_keystroke(window.into(), Keystroke::parse("up").unwrap());
        cx.run_until_parked();

        window.read_with(cx, |view, _| {
            assert_eq!(view.dropdown_highlight, 1);
        }).expect("window should be readable");
    }

    #[gpui::test]
    async fn g3_preferences_enter_applies_highlighted_item(cx: &mut TestAppContext) {
        init_preferences_test_app(cx);
        let window = cx.update(|cx| {
            open_preferences_window_with_state(
                cx,
                AppPreferences::default(),
                default_theme_options(),
                "Preferences".into(),
            )
        });
        cx.run_until_parked();

        window.update(cx, |view, _, _| {
            view.startup_dropdown_open = true;
        }).expect("window should be updateable");

        cx.dispatch_keystroke(window.into(), Keystroke::parse("down").unwrap());
        cx.run_until_parked();
        cx.dispatch_keystroke(window.into(), Keystroke::parse("enter").unwrap());
        cx.run_until_parked();

        window.read_with(cx, |view, _| {
            assert_eq!(view.startup_open, StartupOpenPreference::LastOpenedFile);
            assert_eq!(view.startup_dropdown_open, false);
            assert_eq!(view.nav, PreferencesNav::Settings);
        }).expect("window should be readable");
    }

    #[gpui::test]
    async fn g4_preferences_theme_dropdown_enter_selects_second_theme(cx: &mut TestAppContext) {
        init_preferences_test_app(cx);
        let theme_options = vec![
            ThemeCatalogEntry { id: "velotype".into(), name: "Velotype".into() },
            ThemeCatalogEntry { id: "velotype-dark".into(), name: "Velotype Dark".into() },
        ];
        let window = cx.update(|cx| {
            open_preferences_window_with_state(
                cx,
                AppPreferences::default(),
                theme_options,
                "Preferences".into(),
            )
        });
        cx.run_until_parked();

        // Navigate to Theme page (two "down" presses on Settings page body)
        cx.dispatch_keystroke(window.into(), Keystroke::parse("down").unwrap());
        cx.run_until_parked();
        cx.dispatch_keystroke(window.into(), Keystroke::parse("down").unwrap());
        cx.run_until_parked();

        window.update(cx, |view, _, _| {
            view.theme_dropdown_open = true;
            view.reset_dropdown_highlight();
        }).expect("window should be updateable");

        cx.dispatch_keystroke(window.into(), Keystroke::parse("down").unwrap());
        cx.run_until_parked();
        cx.dispatch_keystroke(window.into(), Keystroke::parse("enter").unwrap());
        cx.run_until_parked();

        window.read_with(cx, |view, _| {
            assert_eq!(view.selected_theme_id, "velotype-dark");
            assert_eq!(view.theme_dropdown_open, false);
        }).expect("window should be readable");
    }

    #[gpui::test]
    async fn g5_preferences_escape_closes_dropdown_only(cx: &mut TestAppContext) {
        init_preferences_test_app(cx);
        let theme_options = vec![
            ThemeCatalogEntry { id: "velotype".into(), name: "Velotype".into() },
            ThemeCatalogEntry { id: "velotype-dark".into(), name: "Velotype Dark".into() },
        ];
        let window = cx.update(|cx| {
            open_preferences_window_with_state(
                cx,
                AppPreferences::default(),
                theme_options,
                "Preferences".into(),
            )
        });
        cx.run_until_parked();

        // Navigate to Theme page
        cx.dispatch_keystroke(window.into(), Keystroke::parse("down").unwrap());
        cx.run_until_parked();
        cx.dispatch_keystroke(window.into(), Keystroke::parse("down").unwrap());
        cx.run_until_parked();

        window.update(cx, |view, _, _| {
            view.theme_dropdown_open = true;
        }).expect("window should be updateable");

        cx.dispatch_keystroke(window.into(), Keystroke::parse("escape").unwrap());
        cx.run_until_parked();

        window.read_with(cx, |view, _| {
            assert_eq!(view.theme_dropdown_open, false);
            assert_eq!(view.selected_theme_id, "velotype");
        }).expect("window should be readable");
    }

    #[gpui::test]
    async fn escape_closes_preferences_when_no_popup_open(cx: &mut TestAppContext) {
        init_preferences_test_app(cx);
        let window = cx.update(|cx| {
            open_preferences_window_with_state(
                cx,
                AppPreferences::default(),
                default_theme_options(),
                "Preferences".into(),
            )
        });
        cx.run_until_parked();
        assert_eq!(cx.update(|cx| cx.windows().len()), 1);

        cx.dispatch_keystroke(window.into(), Keystroke::parse("escape").unwrap());
        cx.run_until_parked();

        assert_eq!(cx.update(|cx| cx.windows().len()), 0);
    }

    #[gpui::test]
    async fn save_shortcut_saves_and_closes_preferences(cx: &mut TestAppContext) {
        init_preferences_test_app(cx);
        let root = std::env::temp_dir().join(format!(
            "velotype-preferences-save-shortcut-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).expect("temp root should exist");
        let dirs = VelotypeConfigDirs::from_root(&root);

        let window = cx.update(|cx| {
            open_preferences_window_with_state(
                cx,
                AppPreferences::default(),
                default_theme_options(),
                "Preferences".into(),
            )
        });
        cx.run_until_parked();

        window
            .update(cx, |view, _, _| {
                view.config_dirs_override = Some(dirs.clone());
                view.startup_open = StartupOpenPreference::LastOpenedFile;
                assert!(view.has_unsaved_changes());
            })
            .expect("preferences window should be updateable");

        let stroke = if cfg!(target_os = "macos") {
            "cmd-s"
        } else {
            "ctrl-s"
        };
        cx.dispatch_keystroke(window.into(), Keystroke::parse(stroke).unwrap());
        cx.run_until_parked();

        assert_eq!(cx.update(|cx| cx.windows().len()), 0);
        let saved = read_app_preferences_with_dirs(&dirs).expect("preferences should be saved");
        assert_eq!(saved.startup_open, StartupOpenPreference::LastOpenedFile);
        let _ = std::fs::remove_dir_all(root);
    }

    #[gpui::test]
    async fn save_document_action_saves_and_closes_preferences(cx: &mut TestAppContext) {
        init_preferences_test_app(cx);
        let root = std::env::temp_dir().join(format!(
            "velotype-preferences-save-action-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).expect("temp root should exist");
        let dirs = VelotypeConfigDirs::from_root(&root);

        let window = cx.update(|cx| {
            open_preferences_window_with_state(
                cx,
                AppPreferences::default(),
                default_theme_options(),
                "Preferences".into(),
            )
        });
        cx.run_until_parked();

        window
            .update(cx, |view, _, _| {
                view.config_dirs_override = Some(dirs.clone());
                view.startup_open = StartupOpenPreference::LastOpenedFile;
                assert!(view.has_unsaved_changes());
            })
            .expect("preferences window should be updateable");

        cx.dispatch_action(window.into(), SaveDocument);
        cx.run_until_parked();

        assert_eq!(cx.update(|cx| cx.windows().len()), 0);
        let saved = read_app_preferences_with_dirs(&dirs).expect("preferences should be saved");
        assert_eq!(saved.startup_open, StartupOpenPreference::LastOpenedFile);
        let _ = std::fs::remove_dir_all(root);
    }

    fn init_preferences_test_app(cx: &mut TestAppContext) {
        cx.update(|cx| {
            I18nManager::init_with_language_id(cx, "en-US");
            ThemeManager::init_with_theme_id(cx, "velotype");
            crate::components::init(cx);
            EditorSettings::init(cx, true, false, false, false, false);
        });
    }

    fn default_theme_options() -> Vec<ThemeCatalogEntry> {
        vec![ThemeCatalogEntry {
            id: "velotype".into(),
            name: "Velotype".into(),
        }]
    }

    /// Reads the scroll region recorded for a painted tab stop.
    fn stop_region(
        cx: &mut TestAppContext,
        window: WindowHandle<PreferencesWindow>,
        key: &str,
    ) -> Option<ScrollRegion> {
        window
            .update(cx, |view, _, _| {
                view.tab_stops.borrow().get(key).and_then(|stop| stop.region)
            })
            .expect("preferences window should be updateable")
    }

    /// Reads the current category-page selection.
    fn nav_of(cx: &mut TestAppContext, window: WindowHandle<PreferencesWindow>) -> PreferencesNav {
        window
            .read_with(cx, |view, _| view.nav)
            .expect("preferences window should be readable")
    }

    /// Reads the key of the tab stop currently holding focus. Unlike
    /// `focused_key`, this also sees dynamically registered stops such as the
    /// shortcut record/reset buttons, which are absent from `TAB_KEYS`.
    fn focused_stop_key(
        cx: &mut TestAppContext,
        window: WindowHandle<PreferencesWindow>,
    ) -> Option<String> {
        window
            .update(cx, |view, window, _cx| view.focused_tab_key(window))
            .expect("preferences window should be updateable")
    }

    /// Re-anchors focus on the category list and walks down to the page that
    /// sits `steps` entries into the navigation order, then redraws so the
    /// page's tab stops are painted.
    fn focus_page_from_list(
        cx: &mut TestAppContext,
        window: WindowHandle<PreferencesWindow>,
        steps: usize,
    ) {
        window
            .update(cx, |view, window, cx| {
                view.enter_nav(PreferencesNav::Settings, window, cx);
                window.focus(&view.focus_handle, cx);
            })
            .expect("preferences window should be updateable");
        for _ in 0..steps {
            cx.dispatch_keystroke(window.into(), Keystroke::parse("down").unwrap());
            cx.run_until_parked();
        }
        redraw_preferences(cx, window);
    }

    /// Report 1: right arrow must move focus from the category list into the
    /// right-hand page on every page, onto a target owned by that page.
    #[gpui::test]
    async fn prefs_nav_right_arrow_enters_every_page(cx: &mut TestAppContext) {
        init_preferences_test_app(cx);
        let window = cx.update(|cx| {
            open_preferences_window_with_state(
                cx,
                AppPreferences::default(),
                default_theme_options(),
                "Preferences".into(),
            )
        });
        cx.run_until_parked();

        let order = PreferencesWindow::nav_order();
        for (steps, page) in order.iter().enumerate() {
            if steps == 0 {
                // Settings is the initial page with the list focused.
                assert!(
                    window
                        .update(cx, |view, window, _cx| view.focus_handle.is_focused(window))
                        .expect("preferences window should be updateable"),
                    "the category list should hold focus before entering the page"
                );
            } else {
                focus_page_from_list(cx, window, steps);
            }
            assert_eq!(nav_of(cx, window), *page);

            cx.dispatch_keystroke(window.into(), Keystroke::parse("right").unwrap());
            cx.run_until_parked();

            let focused = focused_stop_key(cx, window);
            let Some(key) = focused else {
                panic!(
                    "right arrow from the category list should enter the {page:?} page, but focus stayed on the list"
                );
            };
            assert!(
                matches!(stop_region(cx, window, &key), Some(ScrollRegion::Page(nav)) if nav == *page),
                "focused target {key} on the {page:?} page has region {:?}",
                stop_region(cx, window, &key)
            );
            assert!(
                !window
                    .update(cx, |view, window, _cx| view
                        .focus_handle
                        .is_focused(window))
                    .expect("preferences window should be updateable"),
                "right arrow should move focus off the category list on the {page:?} page"
            );
        }
    }

    /// Regression: a global user keybinding that shadows a bare key (e.g.
    /// `select_next_window = ["right"]`) must not swallow the bare keys the
    /// preferences window handles itself. gpui dispatches keymap bindings
    /// before element listeners, so without the `Some("Preferences")`
    /// `NoAction` reservation the global action fires and focus stays on the
    /// category list.
    #[gpui::test]
    async fn prefs_nav_bare_right_survives_global_user_keybinding(cx: &mut TestAppContext) {
        init_preferences_test_app(cx);
        cx.update(|cx| {
            let mut keybindings = std::collections::BTreeMap::new();
            keybindings.insert(
                "select_next_window".to_string(),
                vec!["right".to_string()],
            );
            cx.on_action(|_: &crate::components::SelectNextWindow, _| {});
            crate::components::install_keybindings(cx, &keybindings);
        });
        let window = cx.update(|cx| {
            open_preferences_window_with_state(
                cx,
                AppPreferences::default(),
                default_theme_options(),
                "Preferences".into(),
            )
        });
        cx.run_until_parked();

        // The global `right` binding must not win: a bare right from the
        // category list enters the Settings page without changing the nav
        // selection.
        cx.dispatch_keystroke(window.into(), Keystroke::parse("right").unwrap());
        cx.run_until_parked();
        assert_eq!(nav_of(cx, window), PreferencesNav::Settings);
        let key = focused_stop_key(cx, window).unwrap_or_else(|| {
            panic!(
                "a bare right should enter the Settings page even when a global user keybinding shadows `right`"
            )
        });
        assert!(
            matches!(
                stop_region(cx, window, &key),
                Some(ScrollRegion::Page(PreferencesNav::Settings))
            ),
            "the focused stop {key} should belong to the Settings page, got {:?}",
            stop_region(cx, window, &key)
        );

        // The same must hold on the Shortcuts page, whose stops are the
        // shortcut record/reset buttons.
        focus_page_from_list(cx, window, 6);
        assert_eq!(nav_of(cx, window), PreferencesNav::Shortcuts);
        cx.dispatch_keystroke(window.into(), Keystroke::parse("right").unwrap());
        cx.run_until_parked();
        assert_eq!(
            focused_stop_key(cx, window).as_deref(),
            Some("prefs-tab-shortcut-0-record"),
            "a bare right on the Shortcuts page should land on the first record button"
        );
        cx.dispatch_keystroke(window.into(), Keystroke::parse("right").unwrap());
        cx.run_until_parked();
        assert_eq!(
            focused_stop_key(cx, window).as_deref(),
            Some("prefs-tab-shortcut-0-reset"),
            "the next bare right should land on the first reset button"
        );
    }

    /// Reports 2 and 3: focus must never strand inside a page. Tab cycles
    /// within the page without dropping focus, and both shift-tab from the
    /// page's first stop and left at the page's left edge release focus back
    /// to the category list.
    #[gpui::test]
    async fn prefs_nav_focus_never_strands_and_releases_to_list(cx: &mut TestAppContext) {
        init_preferences_test_app(cx);
        let window = cx.update(|cx| {
            open_preferences_window_with_state(
                cx,
                AppPreferences::default(),
                default_theme_options(),
                "Preferences".into(),
            )
        });
        cx.run_until_parked();

        let order = PreferencesWindow::nav_order();
        for (steps, page) in order.iter().enumerate() {
            focus_page_from_list(cx, window, steps);
            assert_eq!(nav_of(cx, window), *page);

            // Tab enters the page and cycles over every painted stop without
            // ever dropping focus.
            cx.dispatch_keystroke(window.into(), Keystroke::parse("tab").unwrap());
            cx.run_until_parked();
            let first = focused_stop_key(cx, window).unwrap_or_else(|| {
                panic!("tab should enter the {page:?} page, but focus stayed on the list")
            });
            let total = window
                .update(cx, |view, _, _| view.tab_stops.borrow().len())
                .expect("preferences window should be updateable");
            assert!(total > 0, "the {page:?} page should paint tab stops");
            for round in 1..total {
                cx.dispatch_keystroke(window.into(), Keystroke::parse("tab").unwrap());
                cx.run_until_parked();
                let key = focused_stop_key(cx, window);
                assert!(
                    key.is_some(),
                    "tabbing within the {page:?} page stranded focus after {} of {total} stops (from {first})",
                    round
                );
            }

            // Shift-tab from the page's first stop releases focus back to the
            // category list instead of wrapping inside the page.
            // Walk backwards to the first stop first: from a fresh entry we are
            // on it already, so re-enter the page and press shift-tab once.
            focus_page_from_list(cx, window, steps);
            cx.dispatch_keystroke(window.into(), Keystroke::parse("tab").unwrap());
            cx.run_until_parked();
            assert_eq!(
                focused_stop_key(cx, window).as_deref(),
                Some(first.as_str()),
                "re-entering the {page:?} page should focus its first stop"
            );
            cx.dispatch_keystroke(window.into(), Keystroke::parse("shift-tab").unwrap());
            cx.run_until_parked();
            assert!(
                !focused_stop_key(cx, window).is_some()
                    && window
                        .update(cx, |view, window, _cx| view
                            .focus_handle
                            .is_focused(window))
                        .expect("preferences window should be updateable"),
                "shift-tab from the first stop of the {page:?} page should release focus to the category list"
            );

            // Left at the page's left edge also releases focus to the list.
            // Tab order is not geometric order, so after entering the page we
            // may be on a non-leftmost stop; each left press moves strictly
            // leftward, so walking left at most `total + 1` times must release
            // focus to the list without ever stranding it.
            focus_page_from_list(cx, window, steps);
            cx.dispatch_keystroke(window.into(), Keystroke::parse("tab").unwrap());
            cx.run_until_parked();
            for press in 1..=total + 1 {
                cx.dispatch_keystroke(window.into(), Keystroke::parse("left").unwrap());
                cx.run_until_parked();
                let released = focused_stop_key(cx, window).is_none();
                assert!(
                    released || press <= total,
                    "left from the {page:?} page never released focus to the list after {press} presses"
                );
                if released {
                    break;
                }
            }
            assert!(
                focused_stop_key(cx, window).is_none()
                    && window
                        .update(cx, |view, window, _cx| view
                            .focus_handle
                            .is_focused(window))
                        .expect("preferences window should be updateable"),
                "left at the left edge of the {page:?} page should release focus to the category list"
            );
        }
    }

    /// Report 4: on the shortcuts page, left/right must move focus between the
    /// record and reset buttons of a row.
    #[gpui::test]
    async fn prefs_nav_shortcuts_left_right_moves_between_record_and_reset(
        cx: &mut TestAppContext,
    ) {
        init_preferences_test_app(cx);
        let window = cx.update(|cx| {
            open_preferences_window_with_state(
                cx,
                AppPreferences::default(),
                default_theme_options(),
                "Preferences".into(),
            )
        });
        cx.run_until_parked();

        // Settings -> ... -> Shortcuts is six steps down the navigation order.
        focus_page_from_list(cx, window, 6);
        assert_eq!(nav_of(cx, window), PreferencesNav::Shortcuts);

        cx.dispatch_keystroke(window.into(), Keystroke::parse("tab").unwrap());
        cx.run_until_parked();
        assert_eq!(
            focused_stop_key(cx, window).as_deref(),
            Some("prefs-tab-shortcut-0-record")
        );
        assert_eq!(
            stop_region(cx, window, "prefs-tab-shortcut-0-record"),
            Some(ScrollRegion::Page(PreferencesNav::Shortcuts))
        );

        cx.dispatch_keystroke(window.into(), Keystroke::parse("right").unwrap());
        cx.run_until_parked();
        assert_eq!(
            focused_stop_key(cx, window).as_deref(),
            Some("prefs-tab-shortcut-0-reset"),
            "right arrow should move from record to reset on the same row"
        );

        cx.dispatch_keystroke(window.into(), Keystroke::parse("left").unwrap());
        cx.run_until_parked();
        assert_eq!(
            focused_stop_key(cx, window).as_deref(),
            Some("prefs-tab-shortcut-0-record"),
            "left arrow should move back from reset to record on the same row"
        );
    }

    /// Report 5: a focused switch must activate on Space and Enter. Covers the
    /// settings auto-updates switch and both sidebar visibility switches.
    #[gpui::test]
    async fn prefs_nav_space_and_enter_activate_focused_widgets(cx: &mut TestAppContext) {
        init_preferences_test_app(cx);
        let window = cx.update(|cx| {
            open_preferences_window_with_state(
                cx,
                AppPreferences::default(),
                default_theme_options(),
                "Preferences".into(),
            )
        });
        cx.run_until_parked();
        redraw_preferences(cx, window);

        // Settings page: the auto-updates switch toggles with Space and Enter.
        cx.dispatch_keystroke(window.into(), Keystroke::parse("tab").unwrap());
        cx.run_until_parked();
        assert_eq!(
            focused_stop_key(cx, window).as_deref(),
            Some("prefs-tab-auto-updates")
        );
        let before = window
            .read_with(cx, |view, _| view.auto_download_updates)
            .expect("preferences window should be readable");
        cx.dispatch_keystroke(window.into(), Keystroke::parse("space").unwrap());
        cx.run_until_parked();
        let after = window
            .read_with(cx, |view, _| view.auto_download_updates)
            .expect("preferences window should be readable");
        assert_eq!(
            after, !before,
            "space should toggle the focused auto-updates switch"
        );
        cx.dispatch_keystroke(window.into(), Keystroke::parse("enter").unwrap());
        cx.run_until_parked();
        let restored = window
            .read_with(cx, |view, _| view.auto_download_updates)
            .expect("preferences window should be readable");
        assert_eq!(
            restored, before,
            "enter should toggle the focused auto-updates switch back"
        );
        assert_eq!(
            nav_of(cx, window),
            PreferencesNav::Settings,
            "activating a widget must not change the page"
        );

        // Sidebar page: both visibility switches toggle with Space and Enter.
        focus_page_from_list(cx, window, 5);
        assert_eq!(nav_of(cx, window), PreferencesNav::Sidebar);
        cx.dispatch_keystroke(window.into(), Keystroke::parse("tab").unwrap());
        cx.run_until_parked();
        let key = focused_stop_key(cx, window)
            .expect("tab should enter the sidebar page");
        assert!(
            key == "prefs-tab-sidebar-files-visible" || key == "prefs-tab-sidebar-outline-visible",
            "expected a sidebar switch, got {key}"
        );
        let toggle = |view: &PreferencesWindow| {
            if key == "prefs-tab-sidebar-files-visible" {
                view.files_visible
            } else {
                view.outline_visible
            }
        };
        let before = window
            .read_with(cx, |view, _| toggle(view))
            .expect("preferences window should be readable");
        cx.dispatch_keystroke(window.into(), Keystroke::parse("space").unwrap());
        cx.run_until_parked();
        let after = window
            .read_with(cx, |view, _| toggle(view))
            .expect("preferences window should be readable");
        assert_eq!(
            after, !before,
            "space should toggle the focused {key} switch"
        );
        cx.dispatch_keystroke(window.into(), Keystroke::parse("enter").unwrap());
        cx.run_until_parked();
        let restored = window
            .read_with(cx, |view, _| toggle(view))
            .expect("preferences window should be readable");
        assert_eq!(
            restored, before,
            "enter should toggle the focused {key} switch back"
        );
        assert_eq!(
            nav_of(cx, window),
            PreferencesNav::Sidebar,
            "activating a widget must not change the page"
        );
    }

    #[test]
    fn file_association_button_is_disabled_when_associated_or_busy() {
        use super::FileAssociationStatus::*;
        for state in [Checking, Associating, Associated] {
            assert!(!state.can_associate());
        }
        for state in [
            NotAssociated,
            NeedsConfirmation,
            Failed("unavailable".into()),
        ] {
            assert!(state.can_associate());
            assert!(!state.is_busy());
        }
        assert!(!Associated.is_busy());
        assert!(Checking.is_busy());
        assert!(Associating.is_busy());
    }

    #[test]
    fn missing_preferences_file_returns_defaults() {
        let root = std::env::temp_dir().join(format!(
            "velotype-preferences-missing-{}",
            uuid::Uuid::new_v4()
        ));
        let dirs = VelotypeConfigDirs::from_root(&root);
        let preferences =
            read_app_preferences_with_dirs(&dirs).expect("missing preferences should load");
        assert_eq!(preferences, AppPreferences::default());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn updater_preferences_are_opt_in_and_invalid_values_remain_disabled() {
        for text in [
            "",
            "[updates]\nauto_download = 'yes'",
            "[updates]\nauto_download = false",
        ] {
            let value: toml::Value = toml::from_str(text).unwrap();
            assert!(!super::app_preferences_from_toml_value(&value, "en-US").auto_download_updates);
        }
        let value: toml::Value = toml::from_str("[updates]\nauto_download = true").unwrap();
        let preferences = super::app_preferences_from_toml_value(&value, "en-US");
        assert!(preferences.auto_download_updates);
        let text = toml::to_string(&super::PreferencesFile::from(&preferences)).unwrap();
        assert!(text.contains("[updates]\nauto_download = true"));
    }

    #[test]
    fn partial_or_invalid_preferences_fall_back_by_field() {
        let root = std::env::temp_dir().join(format!(
            "velotype-preferences-partial-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).expect("temp root should exist");
        let dirs = VelotypeConfigDirs::from_root(&root);
        std::fs::write(
            dirs.app_config_file(),
            r#"
                [startup]
                open = "not-valid"

                [theme]
                default_theme_id = "velotype-light"
            "#,
        )
        .expect("preferences should be written");

        let preferences =
            read_app_preferences_with_dirs(&dirs).expect("partial preferences should load");
        assert_eq!(preferences.startup_open, StartupOpenPreference::NewFile);
        assert_eq!(preferences.default_language_id, "en-US");
        assert_eq!(preferences.default_theme_id, "velotype-light");
        assert_eq!(preferences.image_paste_behavior, ImagePasteBehavior::None);
        assert!(!preferences.edit_tables_as_markdown);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn invalid_font_stacks_fall_back_independently() {
        let root = std::env::temp_dir().join(format!(
            "velotype-preferences-invalid-font-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).expect("temp root should exist");
        let dirs = VelotypeConfigDirs::from_root(&root);
        std::fs::write(
            dirs.app_config_file(),
            r#"
                [fonts]
                body_stack = "Georgia, serif"
                code_stack = ""
                ui_stack = "Inter, sans-serif"
            "#,
        )
        .expect("preferences should be written");

        let preferences = read_app_preferences_with_dirs(&dirs).expect("preferences should load");
        assert_eq!(preferences.fonts.body_stack, "Georgia, serif");
        assert_eq!(
            preferences.fonts.code_stack,
            FontPreferences::default().code_stack
        );
        assert_eq!(preferences.fonts.ui_stack, "Inter, sans-serif");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn invalid_image_paste_behavior_falls_back_to_none() {
        let root = std::env::temp_dir().join(format!(
            "velotype-preferences-image-invalid-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).expect("temp root should exist");
        let dirs = VelotypeConfigDirs::from_root(&root);
        std::fs::write(
            dirs.app_config_file(),
            r#"
                [editor]
                image_paste_behavior = "somewhere-dangerous"
            "#,
        )
        .expect("preferences should be written");

        let preferences = read_app_preferences_with_dirs(&dirs).expect("preferences should load");
        assert_eq!(preferences.image_paste_behavior, ImagePasteBehavior::None);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn picgo_settings_round_trip_and_never_use_picgo_as_fallback() {
        let root = std::env::temp_dir().join(format!(
            "velotype-preferences-picgo-{}",
            uuid::Uuid::new_v4()
        ));
        let dirs = VelotypeConfigDirs::from_root(&root);
        let preferences = AppPreferences {
            image_paste_behavior: ImagePasteBehavior::UsePicGo,
            image_paste_fallback: ImagePasteBehavior::CopyToAssetsFolder,
            picgo_server_url: "http://localhost:4444".into(),
            ..AppPreferences::default()
        };
        save_app_preferences_with_dirs(&preferences, &dirs).unwrap();
        assert_eq!(read_app_preferences_with_dirs(&dirs).unwrap(), preferences);
        let text = std::fs::read_to_string(dirs.app_config_file()).unwrap();
        assert!(text.contains("image_paste_behavior = \"use_picgo\""));
        assert!(text.contains("image_paste_fallback = \"copy_to_assets_folder\""));
        assert!(text.contains("picgo_server_url = \"http://localhost:4444\""));
        std::fs::write(dirs.app_config_file(), "[editor]\nimage_paste_behavior = \"use_picgo\"\nimage_paste_fallback = \"use_picgo\"\n").unwrap();
        assert_eq!(
            read_app_preferences_with_dirs(&dirs)
                .unwrap()
                .image_paste_fallback,
            ImagePasteBehavior::None
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn damaged_preferences_file_returns_defaults() {
        let root = std::env::temp_dir().join(format!(
            "velotype-preferences-damaged-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).expect("temp root should exist");
        let dirs = VelotypeConfigDirs::from_root(&root);
        std::fs::write(dirs.app_config_file(), "not = [valid")
            .expect("preferences should be written");

        let preferences =
            read_app_preferences_with_dirs(&dirs).expect("damaged preferences should load");
        assert_eq!(preferences, AppPreferences::default());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn saves_and_reads_preferences() {
        let root = std::env::temp_dir().join(format!(
            "velotype-preferences-save-{}",
            uuid::Uuid::new_v4()
        ));
        let dirs = VelotypeConfigDirs::from_root(&root);
        let preferences = AppPreferences {
            startup_open: StartupOpenPreference::LastOpenedFile,
            foreground_on_launch: false,
            single_instance: false,
            default_language_id: "zh-CN".into(),
            default_theme_id: "velotype-light".into(),
            show_table_headers: false,
            edit_tables_as_markdown: true,
            reveal_source_on_focus: true,
            reveal_image_source_on_click: true,
            reveal_diagram_source_on_double_click: true,
            image_paste_behavior: ImagePasteBehavior::CopyToAssetsFolder,
            image_paste_fallback: ImagePasteBehavior::CopyToAssetsFolder,
            picgo_server_url: DEFAULT_PICGO_SERVER_URL.into(),
            auto_download_updates: true,
            keybindings: BTreeMap::new(),
            status_bar: StatusBarPreferences::default(),
            fonts: FontPreferences {
                body_stack: "Segoe UI, sans-serif".into(),
                code_stack: "Consolas, monospace".into(),
                ui_stack: ".SystemUIFont".into(),
            },
            workspace: WorkspacePreferences::default(),
            search: SearchPreferences::default(),
        };

        save_app_preferences_with_dirs(&preferences, &dirs)
            .expect("preferences should save to config.toml");
        let loaded = read_app_preferences_with_dirs(&dirs).expect("preferences should read back");
        assert_eq!(loaded, preferences);

        let text =
            std::fs::read_to_string(dirs.app_config_file()).expect("config.toml should exist");
        assert!(text.contains("open = \"last_opened_file\""));
        assert!(text.contains("default_language_id = \"zh-CN\""));
        assert!(text.contains("default_theme_id = \"velotype-light\""));
        assert!(text.contains("show_table_headers = false"));
        assert!(text.contains("edit_tables_as_markdown = true"));
        assert!(text.contains("reveal_source_on_focus = true"));
        assert!(text.contains("reveal_image_source_on_click = true"));
        assert!(text.contains("reveal_diagram_source_on_double_click = true"));
        assert!(text.contains("single_instance = false"));
        assert!(text.contains("image_paste_behavior = \"copy_to_assets_folder\""));
        assert!(text.contains("[fonts]"));
        assert!(text.contains("body_stack = \"Segoe UI, sans-serif\""));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn missing_preferences_file_is_created_with_detected_language() {
        let root = std::env::temp_dir().join(format!(
            "velotype-preferences-create-{}",
            uuid::Uuid::new_v4()
        ));
        let dirs = VelotypeConfigDirs::from_root(&root);
        let preferences = load_or_create_app_preferences_with_dirs_and_locales(&dirs, ["zh-HK"])
            .expect("preferences should be created");
        assert_eq!(preferences.default_language_id, "zh-CN");
        assert!(dirs.app_config_file().exists());
        let text =
            std::fs::read_to_string(dirs.app_config_file()).expect("config.toml should exist");
        assert!(text.contains("[language]"));
        assert!(text.contains("default_language_id = \"zh-CN\""));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn legacy_preferences_are_normalized_with_language() {
        let root = std::env::temp_dir().join(format!(
            "velotype-preferences-legacy-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).expect("temp root should exist");
        let dirs = VelotypeConfigDirs::from_root(&root);
        std::fs::write(
            dirs.app_config_file(),
            r#"
                [startup]
                open = "last_opened_file"

                [theme]
                default_theme_id = "velotype-light"
            "#,
        )
        .expect("legacy preferences should be written");

        let preferences = load_or_create_app_preferences_with_dirs_and_locales(&dirs, ["en-GB"])
            .expect("legacy preferences should normalize");
        assert_eq!(
            preferences.startup_open,
            StartupOpenPreference::LastOpenedFile
        );
        assert_eq!(preferences.default_language_id, "en-US");
        assert_eq!(preferences.default_theme_id, "velotype-light");
        let text =
            std::fs::read_to_string(dirs.app_config_file()).expect("config.toml should exist");
        assert!(text.contains("[language]"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn shortcut_toml_unbind_nonstring_entries_fall_back_to_defaults() {
        let root = std::env::temp_dir().join(format!(
            "velotype-preferences-shortcut-nonstring-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).expect("temp root should exist");
        let dirs = VelotypeConfigDirs::from_root(&root);
        std::fs::write(
            dirs.app_config_file(),
            r#"
                [keybindings]
                delete_back = [42]
                delete = [true, []]
            "#,
        )
        .expect("malformed shortcut preferences should be written");

        // Loading normalizes and rewrites the file.
        let preferences = load_or_create_app_preferences_with_dirs_and_locales(&dirs, ["en-US"])
            .expect("preferences should load");
        assert!(!preferences.keybindings.contains_key("delete_back"));
        assert!(!preferences.keybindings.contains_key("delete"));
        let defaults = BTreeMap::new();
        assert_eq!(
            crate::components::resolved_shortcut_keys(
                &preferences.keybindings,
                crate::components::ShortcutCommand::DeleteBack,
            ),
            crate::components::resolved_shortcut_keys(
                &defaults,
                crate::components::ShortcutCommand::DeleteBack,
            )
        );
        assert_eq!(
            crate::components::resolved_shortcut_keys(
                &preferences.keybindings,
                crate::components::ShortcutCommand::Delete,
            ),
            crate::components::resolved_shortcut_keys(
                &defaults,
                crate::components::ShortcutCommand::Delete,
            )
        );

        // The normalization rewrite must not persist an explicit unbind.
        let text =
            std::fs::read_to_string(dirs.app_config_file()).expect("config.toml should exist");
        let value = toml::from_str::<toml::Value>(&text).expect("rewritten file should be TOML");
        let rewritten = value
            .get("keybindings")
            .and_then(|keybindings| keybindings.as_table());
        assert!(
            rewritten
                .map(|table| !table.contains_key("delete_back"))
                .unwrap_or(true),
            "delete_back must not be rewritten as an override: {text}"
        );
        assert!(!text.contains("delete_back = []"));

        // A deep restart keeps the platform defaults.
        let reloaded = read_app_preferences_with_dirs(&dirs).expect("preferences should reload");
        assert!(!reloaded.keybindings.contains_key("delete_back"));
        assert_eq!(
            crate::components::resolved_shortcut_keys(
                &reloaded.keybindings,
                crate::components::ShortcutCommand::DeleteBack,
            ),
            crate::components::resolved_shortcut_keys(
                &defaults,
                crate::components::ShortcutCommand::DeleteBack,
            )
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn shortcut_toml_unbind_empty_array_round_trips_as_unbound() {
        let root = std::env::temp_dir().join(format!(
            "velotype-preferences-shortcut-unbind-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).expect("temp root should exist");
        let dirs = VelotypeConfigDirs::from_root(&root);
        std::fs::write(
            dirs.app_config_file(),
            r#"
                [keybindings]
                delete_back = []
            "#,
        )
        .expect("unbound shortcut preferences should be written");

        let preferences = load_or_create_app_preferences_with_dirs_and_locales(&dirs, ["en-US"])
            .expect("preferences should load");
        assert_eq!(
            preferences.keybindings.get("delete_back"),
            Some(&Vec::new())
        );
        assert!(
            crate::components::resolved_shortcut_keys(
                &preferences.keybindings,
                crate::components::ShortcutCommand::DeleteBack,
            )
            .is_empty(),
            "an explicit unbind must not resolve to platform defaults"
        );

        // The normalization rewrite persists the literal empty array.
        let rewritten =
            std::fs::read_to_string(dirs.app_config_file()).expect("config.toml should exist");
        assert!(
            rewritten.contains("delete_back = []"),
            "normalization must persist the unbind: {rewritten}"
        );

        // Saving an unchanged model keeps the same representation.
        save_app_preferences_with_dirs(&preferences, &dirs).expect("preferences should save");
        let saved = std::fs::read_to_string(dirs.app_config_file()).expect("config.toml exists");
        assert!(saved.contains("delete_back = []"));

        let reloaded = read_app_preferences_with_dirs(&dirs).expect("preferences should reload");
        assert_eq!(reloaded.keybindings.get("delete_back"), Some(&Vec::new()));
        assert!(
            crate::components::resolved_shortcut_keys(
                &reloaded.keybindings,
                crate::components::ShortcutCommand::DeleteBack,
            )
            .is_empty()
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn shortcut_toml_unbind_mixed_array_keeps_valid_keystrokes() {
        let root = std::env::temp_dir().join(format!(
            "velotype-preferences-shortcut-mixed-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).expect("temp root should exist");
        let dirs = VelotypeConfigDirs::from_root(&root);
        std::fs::write(
            dirs.app_config_file(),
            r#"
                [keybindings]
                delete_back = [42, "ctrl-alt-b", true]
            "#,
        )
        .expect("mixed shortcut preferences should be written");

        let preferences = load_or_create_app_preferences_with_dirs_and_locales(&dirs, ["en-US"])
            .expect("preferences should load");
        assert_eq!(
            preferences.keybindings.get("delete_back"),
            Some(&vec!["ctrl-alt-b".to_string()])
        );
        assert_eq!(
            crate::components::resolved_shortcut_keys(
                &preferences.keybindings,
                crate::components::ShortcutCommand::DeleteBack,
            ),
            vec!["ctrl-alt-b".to_string()]
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn saving_preferences_window_preserves_language() {
        let root = std::env::temp_dir().join(format!(
            "velotype-preferences-window-{}",
            uuid::Uuid::new_v4()
        ));
        let dirs = VelotypeConfigDirs::from_root(&root);
        let preferences = AppPreferences {
            startup_open: StartupOpenPreference::NewFile,
            foreground_on_launch: true,
            single_instance: true,
            default_language_id: "zh-CN".into(),
            default_theme_id: "velotype".into(),
            show_table_headers: true,
            edit_tables_as_markdown: false,
            reveal_source_on_focus: false,
            reveal_image_source_on_click: false,
            reveal_diagram_source_on_double_click: false,
            image_paste_behavior: ImagePasteBehavior::None,
            image_paste_fallback: ImagePasteBehavior::None,
            picgo_server_url: DEFAULT_PICGO_SERVER_URL.into(),
            auto_download_updates: false,
            keybindings: BTreeMap::new(),
            status_bar: StatusBarPreferences::default(),
            fonts: FontPreferences::default(),
            workspace: WorkspacePreferences::default(),
            search: SearchPreferences::default(),
        };
        save_app_preferences_with_dirs(&preferences, &dirs)
            .expect("preferences should save to config.toml");

        let saved = save_preferences_from_window_with_dirs(
            StartupOpenPreference::LastOpenedFile,
            false,
            false,
            "velotype-light",
            ImagePasteBehavior::CopyToNamedAssetsFolder,
            ImagePasteBehavior::CopyToNamedAssetsFolder,
            DEFAULT_PICGO_SERVER_URL,
            false,
            false,
            true,
            true,
            false,
            false,
            true,
            true,
            BTreeMap::from([("save_document".to_string(), vec!["ctrl-alt-s".to_string()])]),
            &StatusBarPreferences::default(),
            &FontPreferences::default(),
            &dirs,
        )
        .expect("window preferences should save");
        assert_eq!(saved.default_language_id, "zh-CN");
        assert_eq!(saved.startup_open, StartupOpenPreference::LastOpenedFile);
        assert!(!saved.foreground_on_launch);
        assert!(!saved.single_instance);
        assert_eq!(saved.default_theme_id, "velotype-light");
        assert_eq!(
            saved.image_paste_behavior,
            ImagePasteBehavior::CopyToNamedAssetsFolder
        );
        assert_eq!(
            saved.keybindings.get("save_document"),
            Some(&vec!["ctrl-alt-s".to_string()])
        );
        assert!(saved.reveal_source_on_focus);
        assert!(!saved.reveal_image_source_on_click);
        assert!(!saved.reveal_diagram_source_on_double_click);
        assert!(!saved.show_table_headers);
        assert!(saved.edit_tables_as_markdown);
        let _ = std::fs::remove_dir_all(root);
    }

    #[gpui::test]
    async fn preferences_window_activates_and_focuses_on_open(cx: &mut TestAppContext) {
        init_preferences_test_app(cx);

        let handle = cx.update(|cx| {
            open_preferences_window_with_state(
                cx,
                AppPreferences::default(),
                default_theme_options(),
                "Preferences".into(),
            )
        });
        cx.run_until_parked();

        let active_window = cx.update(|cx| cx.active_window().expect("window should be active"));
        assert_eq!(active_window.window_id(), handle.window_id());
        handle
            .update(cx, |preferences, _window, _cx| {
                assert_eq!(preferences.nav, super::PreferencesNav::Settings);
            })
            .expect("preferences window should be updateable");
        assert!(
            handle
                .update(cx, |preferences, window, _cx| preferences
                    .focus_handle
                    .is_focused(window))
                .expect("preferences window should be updateable")
        );
        assert!(
            !handle
                .update(cx, |preferences, _window, _cx| preferences
                    .has_unsaved_changes())
                .expect("preferences window should be updateable")
        );
    }

    #[cfg(target_os = "windows")]
    #[gpui::test]
    async fn preferences_file_association_check_completes_in_background(cx: &mut TestAppContext) {
        init_preferences_test_app(cx);
        let handle = cx.update(|cx| {
            open_preferences_window_with_state(
                cx,
                AppPreferences::default(),
                default_theme_options(),
                "Preferences".into(),
            )
        });
        cx.run_until_parked();
        handle
            .update(cx, |preferences, _window, _cx| {
                assert!(
                    matches!(
                        preferences.file_associations,
                        super::FileAssociationStatus::Associated
                            | super::FileAssociationStatus::NotAssociated
                    ),
                    "unexpected association check result: {:?}",
                    preferences.file_associations
                );
                assert!(!preferences.has_unsaved_changes());
            })
            .unwrap();
    }

    #[gpui::test]
    async fn preferences_dirty_state_tracks_draft_changes(cx: &mut TestAppContext) {
        init_preferences_test_app(cx);

        let handle = cx.update(|cx| {
            open_preferences_window_with_state(
                cx,
                AppPreferences::default(),
                default_theme_options(),
                "Preferences".into(),
            )
        });
        cx.run_until_parked();

        handle
            .update(cx, |preferences, _window, _cx| {
                assert!(!preferences.has_unsaved_changes());
                preferences.file_associations = super::FileAssociationStatus::Associated;
                assert!(!preferences.has_unsaved_changes());
                preferences.file_associations = super::FileAssociationStatus::NotAssociated;
                assert!(!preferences.has_unsaved_changes());
                preferences.startup_open = StartupOpenPreference::LastOpenedFile;
                assert!(preferences.has_unsaved_changes());
                preferences.startup_open = StartupOpenPreference::NewFile;
                assert!(!preferences.has_unsaved_changes());

                preferences.foreground_on_launch = !preferences.foreground_on_launch;
                assert!(preferences.has_unsaved_changes());
                preferences.foreground_on_launch = !preferences.foreground_on_launch;
                assert!(!preferences.has_unsaved_changes());

                preferences.single_instance = !preferences.single_instance;
                assert!(preferences.has_unsaved_changes());
                preferences.single_instance = !preferences.single_instance;
                assert!(!preferences.has_unsaved_changes());

                preferences.image_paste_behavior = ImagePasteBehavior::CopyToAssetsFolder;
                assert!(preferences.has_unsaved_changes());
                preferences.image_paste_behavior = ImagePasteBehavior::None;
                assert!(!preferences.has_unsaved_changes());

                preferences.image_paste_behavior = ImagePasteBehavior::UsePicGo;
                assert!(preferences.has_unsaved_changes());
                preferences.image_paste_behavior = ImagePasteBehavior::None;
                preferences.picgo_server_url = "http://localhost:40000".into();
                assert!(preferences.has_unsaved_changes());
                preferences.picgo_server_url = DEFAULT_PICGO_SERVER_URL.into();
                assert!(!preferences.has_unsaved_changes());

                preferences.auto_download_updates = true;
                assert!(preferences.has_unsaved_changes());
                preferences.auto_download_updates = false;
                assert!(!preferences.has_unsaved_changes());

                preferences
                    .keybindings
                    .insert("save_document".into(), vec!["ctrl-alt-s".into()]);
                assert!(preferences.has_unsaved_changes());
            })
            .expect("preferences window should be updateable");
    }

    #[gpui::test]
    async fn font_input_changes_update_the_preferences_draft(cx: &mut TestAppContext) {
        init_preferences_test_app(cx);
        let handle = cx.update(|cx| {
            open_preferences_window_with_state(
                cx,
                AppPreferences::default(),
                default_theme_options(),
                "Preferences".into(),
            )
        });
        cx.run_until_parked();
        let input = handle
            .update(cx, |preferences, _window, _cx| {
                preferences.body_font_input.clone()
            })
            .expect("preferences window should be updateable");
        input.update(cx, |input, cx| input.set_value("Georgia, serif", cx));
        cx.run_until_parked();
        handle
            .update(cx, |preferences, _window, _cx| {
                assert_eq!(preferences.fonts.body_stack, "Georgia, serif");
                assert!(preferences.has_unsaved_changes());
            })
            .expect("preferences window should be updateable");

        input.update(cx, |input, cx| input.set_value("", cx));
        cx.run_until_parked();
        handle
            .update(cx, |preferences, _window, cx| {
                let strings = cx.global::<I18nManager>().strings();
                assert_eq!(
                    preferences.font_validation_error(strings).as_deref(),
                    Some("Body font: Enter at least one font family.")
                );
            })
            .expect("preferences window should expose live font validation");
    }

    /// Regression: a focused `SingleLineInput` must handle bare arrow keys so
    /// the caret moves inside the field. The preferences window reserves the
    /// bare `left`/`right`/`up`/`down` keys as `NoAction` under the
    /// `"Preferences"` key context for its own navigation; that reservation
    /// must not swallow the arrows once a text field inside the window holds
    /// focus. Shift+arrows still extend the selection.
    #[gpui::test]
    async fn font_input_bare_arrows_move_the_caret(cx: &mut TestAppContext) {
        init_preferences_test_app(cx);
        // Mirror the real threat the preferences reservation defends against:
        // a global (contextless) user keybinding that shadows a bare arrow.
        cx.update(|cx| {
            let mut keybindings = std::collections::BTreeMap::new();
            keybindings.insert(
                "select_next_window".to_string(),
                vec!["right".to_string()],
            );
            cx.on_action(|_: &crate::components::SelectNextWindow, _| {});
            crate::components::install_keybindings(cx, &keybindings);
        });
        let handle = cx.update(|cx| {
            open_preferences_window_with_state(
                cx,
                AppPreferences::default(),
                default_theme_options(),
                "Preferences".into(),
            )
        });
        cx.run_until_parked();
        let input = handle
            .update(cx, |preferences, _window, _cx| {
                preferences.body_font_input.clone()
            })
            .expect("preferences window should be updateable");
        input.update(cx, |input, cx| input.set_value("Arial", cx));
        cx.run_until_parked();

        // Render the Theme page that hosts the Body Font field, then focus it.
        handle
            .update(cx, |preferences, window, cx| {
                preferences.enter_nav(PreferencesNav::Theme, window, cx);
            })
            .expect("preferences window should be updateable");
        redraw_preferences(cx, handle);
        handle
            .update(cx, |preferences, window, cx| {
                let focus = preferences.body_font_input.read(cx).focus_handle(cx);
                window.focus(&focus, cx);
            })
            .expect("preferences window should be updateable");
        cx.run_until_parked();

        // The caret starts at the end of "Arial".
        assert_eq!(
            input.update(cx, |input, _| input.caret()),
            5,
            "caret should start at the end of the value"
        );

        // Bare Left moves the caret back one grapheme.
        cx.dispatch_keystroke(handle.into(), Keystroke::parse("left").unwrap());
        cx.run_until_parked();
        assert_eq!(
            input.update(cx, |input, _| input.caret()),
            4,
            "bare left should move the caret back one grapheme"
        );

        // Bare Right advances the caret one grapheme.
        cx.dispatch_keystroke(handle.into(), Keystroke::parse("right").unwrap());
        cx.run_until_parked();
        assert_eq!(
            input.update(cx, |input, _| input.caret()),
            5,
            "bare right should advance the caret one grapheme"
        );

        // Shift+Right extends the selection instead of just moving the caret.
        cx.dispatch_keystroke(handle.into(), Keystroke::parse("left").unwrap());
        cx.run_until_parked();
        cx.dispatch_keystroke(
            handle.into(),
            Keystroke::parse("shift-right").unwrap(),
        );
        cx.run_until_parked();
        assert_eq!(
            input.update(cx, |input, _| input.selection()),
            4..5,
            "shift+right should extend the selection by one grapheme"
        );
    }

    #[gpui::test]
    async fn applying_saved_preferences_keeps_window_open_and_focused(cx: &mut TestAppContext) {
        init_preferences_test_app(cx);

        let handle = cx.update(|cx| {
            open_preferences_window_with_state(
                cx,
                AppPreferences::default(),
                default_theme_options(),
                "Preferences".into(),
            )
        });
        cx.run_until_parked();

        handle
            .update(cx, |preferences, window, cx| {
                preferences.startup_open = StartupOpenPreference::LastOpenedFile;
                assert!(preferences.has_unsaved_changes());
                let saved = AppPreferences {
                    startup_open: StartupOpenPreference::LastOpenedFile,
                    ..AppPreferences::default()
                };
                preferences.apply_saved_preferences(saved, window, cx);
            })
            .expect("preferences window should be updateable");
        cx.run_until_parked();

        assert_eq!(cx.update(|cx| cx.windows().len()), 1);
        let active_window = cx.update(|cx| cx.active_window().expect("window should be active"));
        assert_eq!(active_window.window_id(), handle.window_id());
        assert!(
            handle
                .update(cx, |preferences, window, _cx| preferences
                    .focus_handle
                    .is_focused(window))
                .expect("preferences window should remain updateable")
        );
        assert!(
            !handle
                .update(cx, |preferences, _window, _cx| preferences
                    .has_unsaved_changes())
                .expect("preferences window should remain updateable")
        );
    }

    #[test]
    fn saves_and_reads_workspace_preferences() {
        let root = std::env::temp_dir().join(format!(
            "velotype-preferences-workspace-save-{}",
            uuid::Uuid::new_v4()
        ));
        let dirs = VelotypeConfigDirs::from_root(&root);
        let preferences = AppPreferences {
            workspace: WorkspacePreferences {
                drawer_open: true,
                files_open: false,
                outline_open: true,
                files_visible: true,
                outline_visible: true,
            },
            ..AppPreferences::default()
        };

        save_app_preferences_with_dirs(&preferences, &dirs)
            .expect("preferences should save to config.toml");
        let loaded = read_app_preferences_with_dirs(&dirs).expect("preferences should read back");
        assert!(loaded.workspace.drawer_open);
        assert!(!loaded.workspace.files_open);
        assert!(loaded.workspace.outline_open);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn missing_workspace_table_defaults_to_both_open() {
        let root = std::env::temp_dir().join(format!(
            "velotype-preferences-workspace-missing-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).expect("temp root should exist");
        let dirs = VelotypeConfigDirs::from_root(&root);
        std::fs::write(
            dirs.app_config_file(),
            r#"
                [theme]
                default_theme_id = "velotype-light"
            "#,
        )
        .expect("preferences should be written");

        let preferences = read_app_preferences_with_dirs(&dirs).expect("preferences should load");
        assert_eq!(preferences.workspace, WorkspacePreferences::default());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn partial_workspace_table_falls_back_by_field() {
        let root = std::env::temp_dir().join(format!(
            "velotype-preferences-workspace-partial-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).expect("temp root should exist");
        let dirs = VelotypeConfigDirs::from_root(&root);
        std::fs::write(
            dirs.app_config_file(),
            r#"
                [workspace]
                files_open = false
            "#,
        )
        .expect("preferences should be written");

        let preferences = read_app_preferences_with_dirs(&dirs).expect("preferences should load");
        assert!(!preferences.workspace.drawer_open);
        assert!(!preferences.workspace.files_open);
        assert!(preferences.workspace.outline_open);
        let _ = std::fs::remove_dir_all(root);
    }

    #[gpui::test]
    async fn edit_tables_as_markdown_defaults_to_false_with_no_global(cx: &mut TestAppContext) {
        // No `EditorSettings::init` call: the getter must not depend on the
        // developer's own config.toml, so tests never observe their config.
        let enabled = cx.update(|cx| EditorSettings::edit_tables_as_markdown(cx));
        assert!(!enabled);
    }

    #[gpui::test]
    async fn edit_tables_as_markdown_setter_round_trips_through_the_global(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| EditorSettings::init(cx, true, false, false, false, false));
        assert!(!cx.update(|cx| EditorSettings::edit_tables_as_markdown(cx)));

        cx.update(|cx| EditorSettings::set_edit_tables_as_markdown(cx, true));
        assert!(cx.update(|cx| EditorSettings::edit_tables_as_markdown(cx)));

        cx.update(|cx| EditorSettings::set_edit_tables_as_markdown(cx, false));
        assert!(!cx.update(|cx| EditorSettings::edit_tables_as_markdown(cx)));
    }

    #[gpui::test]
    async fn reveal_source_on_focus_defaults_to_false_with_no_global(cx: &mut TestAppContext) {
        // No `EditorSettings::init` call: the getter must not depend on the
        // developer's own config.toml, so tests never observe their config.
        let enabled = cx.update(|cx| EditorSettings::reveal_source_on_focus(cx));
        assert!(!enabled);
    }

    #[gpui::test]
    async fn reveal_source_on_focus_setter_round_trips_through_the_global(cx: &mut TestAppContext) {
        cx.update(|cx| EditorSettings::init(cx, true, false, false, false, false));
        assert!(!cx.update(|cx| EditorSettings::reveal_source_on_focus(cx)));

        cx.update(|cx| EditorSettings::set_reveal_source_on_focus(cx, true));
        assert!(cx.update(|cx| EditorSettings::reveal_source_on_focus(cx)));

        cx.update(|cx| EditorSettings::set_reveal_source_on_focus(cx, false));
        assert!(!cx.update(|cx| EditorSettings::reveal_source_on_focus(cx)));
    }

    #[gpui::test]
    async fn reveal_image_source_on_click_defaults_to_false_with_no_global(
        cx: &mut TestAppContext,
    ) {
        // No `EditorSettings::init` call: the getter must not depend on the
        // developer's own config.toml, so tests never observe their config.
        let enabled = cx.update(|cx| EditorSettings::reveal_image_source_on_click(cx));
        assert!(!enabled);
    }

    #[gpui::test]
    async fn reveal_image_source_on_click_setter_round_trips_through_the_global(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| EditorSettings::init(cx, true, false, false, false, false));
        assert!(!cx.update(|cx| EditorSettings::reveal_image_source_on_click(cx)));

        cx.update(|cx| EditorSettings::set_reveal_image_source_on_click(cx, true));
        assert!(cx.update(|cx| EditorSettings::reveal_image_source_on_click(cx)));

        cx.update(|cx| EditorSettings::set_reveal_image_source_on_click(cx, false));
        assert!(!cx.update(|cx| EditorSettings::reveal_image_source_on_click(cx)));
    }

    #[gpui::test]
    async fn reveal_diagram_source_on_double_click_defaults_to_false_with_no_global(
        cx: &mut TestAppContext,
    ) {
        // No `EditorSettings::init` call: the getter must not depend on the
        // developer's own config.toml, so tests never observe their config.
        let enabled = cx.update(|cx| EditorSettings::reveal_diagram_source_on_double_click(cx));
        assert!(!enabled);
    }

    #[gpui::test]
    async fn reveal_diagram_source_on_double_click_setter_round_trips_through_the_global(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| EditorSettings::init(cx, true, false, false, false, false));
        assert!(!cx.update(|cx| EditorSettings::reveal_diagram_source_on_double_click(cx)));

        cx.update(|cx| EditorSettings::set_reveal_diagram_source_on_double_click(cx, true));
        assert!(cx.update(|cx| EditorSettings::reveal_diagram_source_on_double_click(cx)));

        cx.update(|cx| EditorSettings::set_reveal_diagram_source_on_double_click(cx, false));
        assert!(!cx.update(|cx| EditorSettings::reveal_diagram_source_on_double_click(cx)));
    }

    #[test]
    fn test_dropdown_placement_fits_below() {
        let trigger = Bounds {
            origin: Point { x: px(100.0), y: px(100.0) },
            size: Size { width: px(100.0), height: px(32.0) },
        };
        let placement = dropdown_panel_placement(trigger, 100.0, 1000.0, 1000.0, 50.0);
        assert!(!placement.above);
        assert_eq!(placement.offset, 100.0 + 32.0 + DROPDOWN_PANEL_GAP);
    }

    #[test]
    fn test_dropdown_placement_fits_above() {
        let trigger = Bounds {
            origin: Point { x: px(100.0), y: px(500.0) },
            size: Size { width: px(100.0), height: px(32.0) },
        };
        let placement = dropdown_panel_placement(trigger, 100.0, 1000.0, 600.0, 50.0);
        assert!(placement.above);
        assert!(placement.offset >= 50.0 + 100.0);
    }

    #[test]
    fn test_dropdown_placement_neither_fits() {
        let trigger = Bounds {
            origin: Point { x: px(100.0), y: px(300.0) },
            size: Size { width: px(100.0), height: px(32.0) },
        };
        let placement = dropdown_panel_placement(trigger, 300.0, 1000.0, 400.0, 50.0);
        assert!(placement.max_height < 300.0);
    }

    #[test]
    fn test_reveal_scroll_offset_visible_target_unchanged() {
        let viewport = Bounds {
            origin: Point { x: px(0.0), y: px(100.0) },
            size: Size { width: px(400.0), height: px(300.0) },
        };
        let target = Bounds {
            origin: Point { x: px(20.0), y: px(200.0) },
            size: Size { width: px(100.0), height: px(30.0) },
        };
        let offset = Point { x: px(0.0), y: px(-50.0) };
        assert_eq!(reveal_scroll_offset(viewport, target, offset, px(24.0)), offset);
    }

    #[test]
    fn test_reveal_scroll_offset_below_fold_restores_bottom_margin() {
        let viewport = Bounds {
            origin: Point { x: px(0.0), y: px(100.0) },
            size: Size { width: px(400.0), height: px(300.0) },
        };
        // Target straddles the bottom edge: bottom_gap is -20, under the margin.
        let target = Bounds {
            origin: Point { x: px(20.0), y: px(390.0) },
            size: Size { width: px(100.0), height: px(30.0) },
        };
        let offset = Point { x: px(0.0), y: px(-50.0) };
        let next = reveal_scroll_offset(viewport, target, offset, px(24.0));
        // Scrolling down by the deficit keeps x and moves y further negative.
        assert_eq!(next, Point { x: px(0.0), y: px(-94.0) });
        assert!(next.y < offset.y);
        // Applying the new offset shifts the target up by 44, so the bottom
        // gap becomes exactly the margin: -20 - (-94 - -50) == 24.
        let shifted_bottom_gap = (viewport.origin.y.as_f32() + viewport.size.height.as_f32())
            - (target.origin.y.as_f32()
                + target.size.height.as_f32()
                + (next.y.as_f32() - offset.y.as_f32()));
        assert_eq!(shifted_bottom_gap, 24.0);
    }

    #[test]
    fn test_reveal_scroll_offset_above_fold_restores_top_margin() {
        let viewport = Bounds {
            origin: Point { x: px(0.0), y: px(100.0) },
            size: Size { width: px(400.0), height: px(300.0) },
        };
        // Target sits above the viewport: top_gap is -40 with the offset at -200.
        let target = Bounds {
            origin: Point { x: px(20.0), y: px(60.0) },
            size: Size { width: px(100.0), height: px(30.0) },
        };
        let offset = Point { x: px(0.0), y: px(-200.0) };
        let next = reveal_scroll_offset(viewport, target, offset, px(24.0));
        // Scrolling back up by the deficit is smaller in magnitude than offset.
        assert_eq!(next, Point { x: px(0.0), y: px(-136.0) });
        assert!(next.y > offset.y);
        // Applying the new offset shifts the target down by 64, so the top
        // gap becomes exactly the margin: -40 + 64 == 24.
        let shifted_top_gap = (target.origin.y.as_f32() + (next.y.as_f32() - offset.y.as_f32()))
            - viewport.origin.y.as_f32();
        assert_eq!(shifted_top_gap, 24.0);
    }

    #[test]
    fn test_reveal_scroll_offset_tall_target_pins_top_and_clamps() {
        let viewport = Bounds {
            origin: Point { x: px(0.0), y: px(100.0) },
            size: Size { width: px(400.0), height: px(300.0) },
        };
        // Taller than the viewport height minus twice the margin (252), so
        // the tall-target branch wins: top-aligned to viewport.top() + margin.
        let target = Bounds {
            origin: Point { x: px(20.0), y: px(110.0) },
            size: Size { width: px(100.0), height: px(400.0) },
        };
        let offset = Point { x: px(0.0), y: px(30.0) };
        let next = reveal_scroll_offset(viewport, target, offset, px(24.0));
        // 30 + 24 - 10 = 44 would overshoot the top; the clamp pins it to 0.
        assert_eq!(next, Point { x: px(0.0), y: px(0.0) });
    }

    #[gpui::test]
    async fn nav_border_color_marks_only_the_focused_active_item(cx: &mut TestAppContext) {
        init_preferences_test_app(cx);
        let theme = cx.update(|cx| cx.global::<ThemeManager>().current().clone());
        assert_eq!(
            nav_border_color(&theme, true, true),
            focus_ring_color(theme.colors.dialog_primary_button_bg)
        );
        assert_eq!(nav_border_color(&theme, true, true), Hsla::from(rgba(0x1d4ed8ff)));
        assert_eq!(nav_border_color(&theme, true, false), Hsla::transparent_black());
        assert_eq!(nav_border_color(&theme, false, true), Hsla::transparent_black());
    }

    #[test]
    fn focus_ring_color_stays_visible_on_light_and_dark_fills() {
        assert_eq!(focus_ring_color(Hsla::from(rgba(0xf4f4f5ff))), Hsla::from(rgba(0x1d4ed8ff)));
        assert_eq!(focus_ring_color(Hsla::from(rgba(0x2563ebff))), Hsla::from(rgba(0xfbbf24ff)));
        assert_eq!(focus_ring_color(Hsla::from(rgba(0x18181bff))), Hsla::from(rgba(0xfbbf24ff)));
        assert_ne!(focus_ring_color(Hsla::from(rgba(0x2563ebff))), Hsla::transparent_black());
    }

    #[gpui::test]
    async fn nav_list_focus_drives_nav_focus_ring(cx: &mut TestAppContext) {
        init_preferences_test_app(cx);
        let theme_options = vec![ThemeCatalogEntry { id: "velotype".into(), name: "Velotype".into() }];
        let window = cx.update(|cx| {
            open_preferences_window_with_state(cx, AppPreferences::default(), theme_options, "Preferences".into())
        });
        cx.run_until_parked();
        redraw_preferences(cx, window);

        let focused = window
            .update(cx, |view, window, _cx| view.focus_handle.is_focused(window))
            .expect("preferences window should be updateable");
        assert!(focused, "category list should hold focus when the window opens");
        assert_eq!(
            window
                .read_with(cx, |view, _| view.nav)
                .expect("preferences window should be readable"),
            PreferencesNav::Settings
        );

        cx.dispatch_keystroke(window.into(), Keystroke::parse("tab").unwrap());
        cx.run_until_parked();

        let focused = window
            .update(cx, |view, window, _cx| view.focus_handle.is_focused(window))
            .expect("preferences window should be updateable");
        assert!(!focused, "tab should move focus off the category list root");
    }

    #[gpui::test]
    async fn f16_preferences_sidebar_rows_toggle_with_space_and_enter(cx: &mut TestAppContext) {
        const SIDEBAR: [&str; 2] = [
            "prefs-tab-sidebar-files-visible",
            "prefs-tab-sidebar-outline-visible",
        ];

        init_preferences_test_app(cx);
        let window = cx.update(|cx| {
            open_preferences_window_with_state(
                cx,
                AppPreferences::default(),
                default_theme_options(),
                "Preferences".into(),
            )
        });
        cx.run_until_parked();

        // Settings, File, Theme, Image, Editor, Sidebar
        for _ in 0..5 {
            cx.dispatch_keystroke(window.into(), Keystroke::parse("down").unwrap());
            cx.run_until_parked();
        }
        redraw_preferences(cx, window);
        assert_eq!(
            window
                .read_with(cx, |view, _| view.nav)
                .expect("preferences window should be readable"),
            PreferencesNav::Sidebar
        );

        cx.dispatch_keystroke(window.into(), Keystroke::parse("right").unwrap());
        cx.run_until_parked();
        redraw_preferences(cx, window);
        assert_eq!(
            focused_key(cx, window, &SIDEBAR).as_deref(),
            Some(SIDEBAR[0])
        );

        let files_before = window
            .read_with(cx, |view, _| view.files_visible)
            .expect("preferences window should be readable");
        cx.dispatch_keystroke(window.into(), Keystroke::parse("space").unwrap());
        cx.run_until_parked();
        redraw_preferences(cx, window);
        let files_after_space = window
            .read_with(cx, |view, _| view.files_visible)
            .expect("preferences window should be readable");
        assert_ne!(files_after_space, files_before);
        assert_eq!(
            focused_key(cx, window, &SIDEBAR).as_deref(),
            Some(SIDEBAR[0])
        );

        cx.dispatch_keystroke(window.into(), Keystroke::parse("enter").unwrap());
        cx.run_until_parked();
        redraw_preferences(cx, window);
        let files_after_enter = window
            .read_with(cx, |view, _| view.files_visible)
            .expect("preferences window should be readable");
        assert_ne!(files_after_enter, files_after_space);

        cx.dispatch_keystroke(window.into(), Keystroke::parse("down").unwrap());
        cx.run_until_parked();
        redraw_preferences(cx, window);
        assert_eq!(
            focused_key(cx, window, &SIDEBAR).as_deref(),
            Some(SIDEBAR[1])
        );

        let outline_before = window
            .read_with(cx, |view, _| view.outline_visible)
            .expect("preferences window should be readable");
        cx.dispatch_keystroke(window.into(), Keystroke::parse("space").unwrap());
        cx.run_until_parked();
        redraw_preferences(cx, window);
        let outline_after = window
            .read_with(cx, |view, _| view.outline_visible)
            .expect("preferences window should be readable");
        assert_ne!(outline_after, outline_before);
    }

    #[gpui::test]
    async fn f17_arrow_down_scrolls_focused_widget_into_view(cx: &mut TestAppContext) {
        init_preferences_test_app(cx);
        let window = cx.update(|cx| {
            open_preferences_window_with_state(
                cx,
                AppPreferences::default(),
                default_theme_options(),
                "Preferences".into(),
            )
        });
        cx.run_until_parked();
        redraw_preferences(cx, window);

        // Settings, File, Theme, Image, Editor, Sidebar, Shortcuts
        for _ in 0..6 {
            cx.dispatch_keystroke(window.into(), Keystroke::parse("down").unwrap());
            cx.run_until_parked();
        }
        assert_eq!(
            window
                .read_with(cx, |view, _| view.nav)
                .expect("preferences window should be readable"),
            PreferencesNav::Shortcuts
        );
        redraw_preferences(cx, window);

        // Right from the category list enters the first widget on the page.
        cx.dispatch_keystroke(window.into(), Keystroke::parse("right").unwrap());
        cx.run_until_parked();
        redraw_preferences(cx, window);
        let shortcut_keys: Vec<String> = (0..40)
            .flat_map(|index| {
                ["record", "reset"].map(|suffix| format!("prefs-tab-shortcut-{index}-{suffix}"))
            })
            .collect();
        let shortcut_key_refs: Vec<&str> =
            shortcut_keys.iter().map(String::as_str).collect();
        assert_eq!(
            focused_key(cx, window, &shortcut_key_refs).as_deref(),
            Some("prefs-tab-shortcut-0-record")
        );

        let handle = window
            .read_with(cx, |view, _| {
                view.page_scroll_handles
                    .borrow()
                    .get("preferences-shortcuts-scroll")
                    .cloned()
            })
            .expect("preferences window should be readable")
            .expect("shortcuts page should register its scroll handle");
        assert_eq!(handle.offset().y, px(0.0));

        // Walk far enough down the shortcuts list that focus passes the fold.
        for _ in 0..15 {
            cx.dispatch_keystroke(window.into(), Keystroke::parse("down").unwrap());
            cx.run_until_parked();
            redraw_preferences(cx, window);
        }

        assert_eq!(
            window
                .read_with(cx, |view, _| view.nav)
                .expect("preferences window should be readable"),
            PreferencesNav::Shortcuts
        );
        let offset = handle.offset();
        assert!(
            offset.y < px(0.0),
            "focused widget should be scrolled into view, offset stayed at {offset:?}"
        );

        // The focused widget sits inside the visible viewport (sub-pixel slack).
        let focused = window
            .update(cx, |view, window, _cx| view.focused_tab_key(window))
            .expect("preferences window should be readable")
            .expect("a shortcuts widget should still be focused");
        let (target, viewport) = window
            .read_with(cx, |view, _| {
                (
                    view.tab_stops
                        .borrow()
                        .get(&focused)
                        .expect("focused widget should be painted")
                        .bounds,
                    view.page_scroll_handle("preferences-shortcuts-scroll").bounds(),
                )
            })
            .expect("preferences window should be readable");
        assert!(
            target.top() >= viewport.top() - px(0.5)
                && target.bottom() <= viewport.bottom() + px(0.5),
            "focused widget {focused} at {target:?} should sit inside viewport {viewport:?}"
        );
    }

    #[test]
    fn page_scroll_id_covers_every_nav_variant() {
        assert_eq!(
            page_scroll_id(PreferencesNav::Settings),
            "preferences-settings-scroll"
        );
        assert_eq!(
            page_scroll_id(PreferencesNav::File),
            "preferences-file-scroll"
        );
        assert_eq!(
            page_scroll_id(PreferencesNav::Theme),
            "preferences-theme-scroll"
        );
        assert_eq!(
            page_scroll_id(PreferencesNav::Image),
            "preferences-image-scroll"
        );
        assert_eq!(
            page_scroll_id(PreferencesNav::Editor),
            "preferences-editor-scroll"
        );
        assert_eq!(
            page_scroll_id(PreferencesNav::Sidebar),
            "preferences-sidebar-scroll"
        );
        assert_eq!(
            page_scroll_id(PreferencesNav::Shortcuts),
            "preferences-shortcuts-scroll"
        );
        assert_eq!(
            page_scroll_id(PreferencesNav::StatusBar),
            "preferences-statusbar-scroll"
        );
    }

    #[gpui::test]
    async fn theme_arrow_down_scrolls_focused_widget_into_view(
        cx: &mut TestAppContext,
    ) {
        init_preferences_test_app(cx);
        let window = cx.update(|cx| {
            open_preferences_window_with_state(
                cx,
                AppPreferences::default(),
                default_theme_options(),
                "Preferences".into(),
            )
        });
        cx.run_until_parked();
        redraw_preferences(cx, window);

        // Settings, File, Theme
        for _ in 0..2 {
            cx.dispatch_keystroke(window.into(), Keystroke::parse("down").unwrap());
            cx.run_until_parked();
        }
        assert_eq!(
            window
                .read_with(cx, |view, _| view.nav)
                .expect("preferences window should be readable"),
            PreferencesNav::Theme
        );
        redraw_preferences(cx, window);

        // Right from the category list enters the first widget on the page.
        cx.dispatch_keystroke(window.into(), Keystroke::parse("right").unwrap());
        cx.run_until_parked();
        redraw_preferences(cx, window);
        let theme_keys: [&str; 4] = [
            "prefs-tab-theme",
            "prefs-tab-font-body",
            "prefs-tab-font-code",
            "prefs-tab-font-ui",
        ];
        assert_eq!(
            focused_key(cx, window, &theme_keys).as_deref(),
            Some("prefs-tab-theme")
        );

        let handle = window
            .read_with(cx, |view, _| {
                view.page_scroll_handles
                    .borrow()
                    .get("preferences-theme-scroll")
                    .cloned()
            })
            .expect("preferences window should be readable")
            .expect("theme page should register its scroll handle");

        // Walk down past the fold; the shared scroller must actually scroll.
        for _ in 0..10 {
            cx.dispatch_keystroke(window.into(), Keystroke::parse("down").unwrap());
            cx.run_until_parked();
            redraw_preferences(cx, window);
        }

        assert!(
            handle.offset().y < px(0.0),
            "focused theme widget should be scrolled into view, offset stayed at {:?}",
            handle.offset()
        );

        // The focused widget sits inside the visible viewport (sub-pixel slack).
        let focused = window
            .update(cx, |view, window, _cx| view.focused_tab_key(window))
            .expect("preferences window should be readable")
            .expect("a theme widget should still be focused");
        let (target, viewport) = window
            .read_with(cx, |view, _| {
                (
                    view.tab_stops
                        .borrow()
                        .get(&focused)
                        .expect("focused widget should be painted")
                        .bounds,
                    view.page_scroll_handle("preferences-theme-scroll").bounds(),
                )
            })
            .expect("preferences window should be readable");
        assert!(
            target.top() >= viewport.top() - px(0.5)
                && target.bottom() <= viewport.bottom() + px(0.5),
            "focused widget {focused} at {target:?} should sit inside viewport {viewport:?}"
        );
    }

    /// Report 20: arrow keys alone must reach every mutating widget on every
    /// preferences page. Shortcuts is skipped on purpose: its Record/Reset
    /// pair sits side by side, so geometric Down ordering is ambiguous.
    #[gpui::test]
    async fn f20_arrow_keys_walk_every_stop_on_each_page(cx: &mut TestAppContext) {
        let pages: [(PreferencesNav, &[&str]); 7] = [
            (PreferencesNav::Settings, &["prefs-tab-auto-updates", "prefs-tab-associate"]),
            (
                PreferencesNav::File,
                &["prefs-tab-startup-open", "prefs-tab-foreground", "prefs-tab-single-instance"],
            ),
            (
                PreferencesNav::Theme,
                &["prefs-tab-theme", "prefs-tab-font-body", "prefs-tab-font-code", "prefs-tab-font-ui"],
            ),
            (
                PreferencesNav::Image,
                &[
                    "prefs-tab-image-paste-action",
                    "prefs-tab-image-reveal-on-click",
                    "prefs-tab-image-reveal-diagram-source",
                ],
            ),
            (
                PreferencesNav::Editor,
                &[
                    "prefs-tab-editor-reveal-source-on-focus",
                    "prefs-tab-editor-show-table-headers",
                    "prefs-tab-editor-tables-as-markdown",
                ],
            ),
            (
                PreferencesNav::Sidebar,
                &["prefs-tab-sidebar-files-visible", "prefs-tab-sidebar-outline-visible"],
            ),
            (
                PreferencesNav::StatusBar,
                &[
                    "prefs-tab-statusbar-enabled",
                    "prefs-tab-statusbar-word-count",
                    "prefs-tab-statusbar-cursor-position",
                    "prefs-tab-statusbar-sidebar-toggle",
                    "prefs-tab-statusbar-mode-switch",
                ],
            ),
        ];

        init_preferences_test_app(cx);
        let window = cx.update(|cx| {
            open_preferences_window_with_state(
                cx,
                AppPreferences::default(),
                default_theme_options(),
                "Preferences".into(),
            )
        });
        cx.run_until_parked();

        let nav = |cx: &mut TestAppContext| {
            window
                .read_with(cx, |view, _| view.nav)
                .expect("preferences window should be readable")
        };
        let press = |cx: &mut TestAppContext, key: &str| {
            cx.dispatch_keystroke(window.into(), Keystroke::parse(key).unwrap());
            cx.run_until_parked();
        };
        let order = PreferencesWindow::nav_order();

        for (page, stops) in pages {
            let index = order
                .iter()
                .position(|nav| *nav == page)
                .expect("page should appear in nav order");
            focus_page_from_list(cx, window, index);
            assert_eq!(nav(cx), page, "should be on the {page:?} page");

            // Right from the category list enters the first stop.
            press(cx, "right");
            assert_eq!(
                focused_key(cx, window, stops).as_deref(),
                Some(stops[0]),
                "right should enter the first stop of the {page:?} page"
            );

            // Down walks the remaining stops in order.
            for (k, stop) in stops.iter().enumerate().skip(1) {
                press(cx, "down");
                redraw_preferences(cx, window);
                assert_eq!(
                    focused_key(cx, window, stops).as_deref(),
                    Some(*stop),
                    "down #{k} on the {page:?} page should reach {stop}"
                );
            }

            // Down on the last stop holds position and must not change the
            // category.
            press(cx, "down");
            redraw_preferences(cx, window);
            assert_eq!(
                focused_key(cx, window, stops).as_deref(),
                Some(stops[stops.len() - 1]),
                "down on the last {page:?} stop should hold position"
            );
            assert_eq!(nav(cx), page, "down on the last {page:?} stop must not change the category");

            // Up returns through every stop back to the first.
            for stop in stops.iter().rev().skip(1) {
                press(cx, "up");
                redraw_preferences(cx, window);
                assert_eq!(
                    focused_key(cx, window, stops).as_deref(),
                    Some(*stop),
                    "up on the {page:?} page should return through every stop"
                );
            }

        }
    }

    #[gpui::test]
    async fn f18_every_page_tab_traversal_is_exact(cx: &mut TestAppContext) {
        let settings: [&str; 2] = ["prefs-tab-auto-updates", "prefs-tab-associate"];
        let file: [&str; 3] = [
            "prefs-tab-startup-open",
            "prefs-tab-foreground",
            "prefs-tab-single-instance",
        ];
        let theme: [&str; 4] = [
            "prefs-tab-theme",
            "prefs-tab-font-body",
            "prefs-tab-font-code",
            "prefs-tab-font-ui",
        ];
        let image: [&str; 3] = [
            "prefs-tab-image-paste-action",
            "prefs-tab-image-reveal-on-click",
            "prefs-tab-image-reveal-diagram-source",
        ];
        let editor: [&str; 3] = [
            "prefs-tab-editor-reveal-source-on-focus",
            "prefs-tab-editor-show-table-headers",
            "prefs-tab-editor-tables-as-markdown",
        ];
        let sidebar: [&str; 2] = [
            "prefs-tab-sidebar-files-visible",
            "prefs-tab-sidebar-outline-visible",
        ];
        let shortcut_keys: Vec<String> = (0..crate::components::shortcut_definitions().len())
            .flat_map(|index| {
                ["record", "reset"].map(|suffix| format!("prefs-tab-shortcut-{index}-{suffix}"))
            })
            .collect();
        assert_eq!(
            crate::components::shortcut_definitions().len(),
            67,
            "shortcut registry changed; review the Shortcuts page traversal list"
        );
        assert_eq!(
            shortcut_keys.len(),
            2 * crate::components::shortcut_definitions().len(),
            "each shortcut row must contribute a record and a reset stop"
        );
        let status_bar: [&str; 5] = [
            "prefs-tab-statusbar-enabled",
            "prefs-tab-statusbar-word-count",
            "prefs-tab-statusbar-cursor-position",
            "prefs-tab-statusbar-sidebar-toggle",
            "prefs-tab-statusbar-mode-switch",
        ];
        let picgo_image: Vec<String> = [
            "prefs-tab-image-picgo-url",
            "prefs-tab-image-paste-action",
            "prefs-tab-image-reveal-on-click",
            "prefs-tab-image-reveal-diagram-source",
        ]
        .iter()
        .map(|key| (*key).to_string())
        .collect();

        let pages: Vec<(&str, Vec<String>)> = vec![
            ("Settings", settings.iter().map(|k| (*k).to_string()).collect()),
            ("File", file.iter().map(|k| (*k).to_string()).collect()),
            ("Theme", theme.iter().map(|k| (*k).to_string()).collect()),
            ("Image", image.iter().map(|k| (*k).to_string()).collect()),
            (
                "Editor",
                editor.iter().map(|k| (*k).to_string()).collect(),
            ),
            ("Sidebar", sidebar.iter().map(|k| (*k).to_string()).collect()),
            ("Shortcuts", shortcut_keys.clone()),
            ("StatusBar", status_bar.iter().map(|k| (*k).to_string()).collect()),
        ];

        init_preferences_test_app(cx);
        let window = cx.update(|cx| {
            open_preferences_window_with_state(
                cx,
                AppPreferences::default(),
                default_theme_options(),
                "Preferences".into(),
            )
        });
        cx.run_until_parked();

        let nav = |cx: &mut TestAppContext| {
            window
                .read_with(cx, |view, _| view.nav)
                .expect("preferences window should be readable")
        };
        let focus_root = |cx: &mut TestAppContext| {
            window
                .update(cx, |view, window, cx| window.focus(&view.focus_handle, cx))
                .expect("preferences window should be updateable");
            redraw_preferences(cx, window);
        };
        // Walks one page: records the focus after every tab, asserts the exact
        // sequence, then asserts one more tab wraps to the first stop.
        let walk_page = |cx: &mut TestAppContext, page_name: &str, expected: &[String]| {
            focus_root(cx);
            let refs: Vec<&str> = expected.iter().map(String::as_str).collect();
            let mut observed: Vec<Option<String>> = Vec::new();
            for _ in 0..expected.len() {
                cx.dispatch_keystroke(window.into(), Keystroke::parse("tab").unwrap());
                cx.run_until_parked();
                observed.push(focused_key(cx, window, &refs));
                redraw_preferences(cx, window);
            }
            let expected_refs: Vec<Option<String>> = expected.iter().cloned().map(Some).collect();
            assert_eq!(
                observed, expected_refs,
                "{page_name} tab traversal should match the expected order"
            );
            cx.dispatch_keystroke(window.into(), Keystroke::parse("tab").unwrap());
            cx.run_until_parked();
            assert_eq!(
                focused_key(cx, window, &refs).as_deref(),
                Some(expected[0].as_str()),
                "{page_name} tab should wrap back to the first stop"
            );
            redraw_preferences(cx, window);
        };

        // Part A: every page of a default preferences window, in nav order.
        let order = PreferencesWindow::nav_order();
        assert_eq!(order.len(), pages.len());
        for (index, (page_name, expected)) in pages.iter().enumerate() {
            assert_eq!(
                nav(cx),
                order[index],
                "{page_name} should be the page reached in nav order"
            );
            walk_page(cx, page_name, expected);

            // Down from the page advances to the next page in nav order.
            focus_root(cx);
            cx.dispatch_keystroke(window.into(), Keystroke::parse("down").unwrap());
            cx.run_until_parked();
            if index + 1 < order.len() {
                assert_eq!(
                    nav(cx),
                    order[index + 1],
                    "down from {page_name} should reach the next page"
                );
            }
        }

        // Part B: with the PicGo behavior enabled, the URL field becomes the
        // first stop of the Image page and is traversed when shown.
        let picgo_preferences = AppPreferences {
            image_paste_behavior: super::ImagePasteBehavior::UsePicGo,
            ..AppPreferences::default()
        };
        let picgo_window = cx.update(|cx| {
            open_preferences_window_with_state(
                cx,
                picgo_preferences,
                default_theme_options(),
                "Preferences".into(),
            )
        });
        cx.run_until_parked();
        focus_page_from_list(cx, picgo_window, 3);
        assert_eq!(
            picgo_window
                .read_with(cx, |view, _| view.nav)
                .expect("preferences window should be readable"),
            PreferencesNav::Image
        );

        let picgo_visual_order = [
            "prefs-tab-image-picgo-url",
            "prefs-tab-image-paste-action",
            "prefs-tab-image-reveal-on-click",
            "prefs-tab-image-reveal-diagram-source",
        ];
        let picgo_bounds: Vec<Bounds<Pixels>> = picgo_visual_order
            .iter()
            .map(|key| {
                picgo_window
                    .read_with(cx, |view, _| {
                        view.tab_stops.borrow().get(*key).map(|stop| stop.bounds)
                    })
                    .expect("preferences window should be readable")
                    .unwrap_or_else(|| {
                        panic!("PicGo Image page should paint a tab stop for {key}")
                    })
            })
            .collect();
        for pair in picgo_bounds.windows(2) {
            assert!(
                pair[0].top() < pair[1].top(),
                "PicGo Image page should paint tab stops in top-to-bottom visual order, got {:?} then {:?}",
                pair[0],
                pair[1]
            );
        }
        assert!(
            picgo_bounds[1].top() < picgo_bounds[2].top()
                && picgo_bounds[1].top() < picgo_bounds[3].top(),
            "PicGo paste-action row should stay above both switch rows, got {:?}",
            picgo_bounds
        );

        let picgo_refs: Vec<&str> = picgo_visual_order.to_vec();
        let mut picgo_observed: Vec<Option<String>> = Vec::new();
        for _ in 0..picgo_visual_order.len() {
            cx.dispatch_keystroke(picgo_window.into(), Keystroke::parse("tab").unwrap());
            cx.run_until_parked();
            picgo_observed.push(focused_key(cx, picgo_window, &picgo_refs));
            redraw_preferences(cx, picgo_window);
        }
        let picgo_expected: Vec<Option<String>> = picgo_visual_order
            .iter()
            .copied()
            .map(|key| Some(key.to_string()))
            .collect();
        assert_eq!(
            picgo_observed, picgo_expected,
            "PicGo Image page tab traversal should match the visual row order"
        );
        cx.dispatch_keystroke(picgo_window.into(), Keystroke::parse("tab").unwrap());
        cx.run_until_parked();
        assert_eq!(
            focused_key(cx, picgo_window, &picgo_refs).as_deref(),
            Some("prefs-tab-image-picgo-url"),
            "PicGo Image page tab should wrap back to the URL field"
        );
        redraw_preferences(cx, picgo_window);
    }

    #[gpui::test]
    async fn f19_dropdown_highlight_scrolls_overlay_rows_into_view(cx: &mut TestAppContext) {
        init_preferences_test_app(cx);
        // 80 themes vastly exceed the overlay's max height, so walking the
        // highlight down the list must scroll the overlay scroller.
        let theme_options: Vec<ThemeCatalogEntry> = (0..80)
            .map(|i| ThemeCatalogEntry {
                id: format!("theme-{i}"),
                name: format!("Theme {i}"),
            })
            .collect();
        let window = cx.update(|cx| {
            open_preferences_window_with_state(
                cx,
                AppPreferences::default(),
                theme_options,
                "Preferences".into(),
            )
        });
        cx.run_until_parked();

        // Navigate to Theme page (two "down" presses on Settings page body).
        cx.dispatch_keystroke(window.into(), Keystroke::parse("down").unwrap());
        cx.run_until_parked();
        cx.dispatch_keystroke(window.into(), Keystroke::parse("down").unwrap());
        cx.run_until_parked();

        window.update(cx, |view, _, _| {
            view.theme_dropdown_open = true;
            view.reset_dropdown_highlight();
        }).expect("window should be updateable");
        // Paint the overlay once so its rows record bounds.
        redraw_preferences(cx, window);

        for _ in 0..60 {
            cx.dispatch_keystroke(window.into(), Keystroke::parse("down").unwrap());
            cx.run_until_parked();
            redraw_preferences(cx, window);
        }

        window.read_with(cx, |view, _| {
            assert_eq!(view.dropdown_highlight, 60);
            let handle = view
                .page_scroll_handles
                .borrow()
                .get("preferences-dropdown-overlay")
                .cloned()
                .expect("dropdown overlay should have a tracked scroll handle");
            assert!(
                handle.offset().y < px(0.0),
                "highlighted row should be scrolled into view, overlay offset was {:?}",
                handle.offset()
            );
            assert!(
                handle.bounds().size.height < px(60.0 * 36.0),
                "overlay viewport should be height-constrained, got {:?}",
                handle.bounds().size.height
            );
            // If the recorded row list is empty here, the prepaint wiring is
            // broken, not the assertion.
            let rows = view.dropdown_row_bounds.borrow();
            let row = rows
                .get(60)
                .copied()
                .expect("row bounds should be recorded for every dropdown row");
            let viewport = handle.bounds();
            assert!(
                row.origin.y >= viewport.origin.y - px(1.0),
                "row 60 top should sit inside the overlay viewport: {row:?} vs {viewport:?}"
            );
            assert!(
                row.origin.y + row.size.height
                    <= viewport.origin.y + viewport.size.height + px(1.0),
                "row 60 bottom should sit inside the overlay viewport: {row:?} vs {viewport:?}"
            );
        }).expect("window should be readable");
    }

    #[gpui::test]
    async fn f18_every_scrollable_page_renders_with_positive_bounds(
        cx: &mut TestAppContext,
    ) {
        init_preferences_test_app(cx);
        let window = cx.update(|cx| {
            open_preferences_window_with_state(
                cx,
                AppPreferences::default(),
                default_theme_options(),
                "Preferences".into(),
            )
        });
        cx.run_until_parked();
        redraw_preferences(cx, window);

        // Walk the full nav order once, checking each page's scroller.
        for step in 0..8 {
            if step > 0 {
                cx.dispatch_keystroke(window.into(), Keystroke::parse("down").unwrap());
                cx.run_until_parked();
            }
            // Return focus to the category list so Right re-enters the pane.
            window
                .update(cx, |view, window, cx| window.focus(&view.focus_handle, cx))
                .expect("preferences window should be updateable");
            redraw_preferences(cx, window);
            let (nav, id) = window
                .read_with(cx, |view, _| (view.nav, page_scroll_id(view.nav)))
                .expect("preferences window should be readable");
            let bounds = window
                .read_with(cx, |view, _| {
                    view.page_scroll_handles
                        .borrow()
                        .get(id)
                        .map(|handle| handle.bounds())
                })
                .expect("preferences window should be readable")
                .unwrap_or_else(|| panic!("{nav:?} should register its scroll handle"));
            assert!(
                bounds.size.width > px(0.0) && bounds.size.height > px(0.0),
                "{nav:?} scroller {id} should have positive bounds after render, got {bounds:?}"
            );

            // Right from the category list must enter the pane spatially, on
            // a stop belonging to the active page's scroll region.
            cx.dispatch_keystroke(window.into(), Keystroke::parse("right").unwrap());
            cx.run_until_parked();
            redraw_preferences(cx, window);
            let entered = window
                .update(cx, |view, window, _cx| view.focused_tab_key(window))
                .expect("preferences window should be readable")
                .unwrap_or_else(|| panic!("{nav:?} should accept focus entry via Right"));
            let entry_region = window
                .read_with(cx, |view, _| {
                    view.tab_stops
                        .borrow()
                        .get(&entered)
                        .and_then(|stop| stop.region)
                })
                .expect("preferences window should be readable");
            assert_eq!(
                entry_region,
                Some(ScrollRegion::Page(nav)),
                "{nav:?}: Right should enter a stop of this page, focused {entered}"
            );

            // Walk far enough that reveal must engage; the focused widget
            // stays inside the scroller's viewport.
            for _ in 0..12 {
                cx.dispatch_keystroke(window.into(), Keystroke::parse("down").unwrap());
                cx.run_until_parked();
                redraw_preferences(cx, window);
            }
            let focused = window
                .update(cx, |view, window, _cx| view.focused_tab_key(window))
                .expect("preferences window should be readable")
                .expect("a page widget should still be focused");
            let (target, viewport) = window
                .read_with(cx, |view, _| {
                    (
                        view.tab_stops
                            .borrow()
                            .get(&focused)
                            .map(|stop| stop.bounds),
                        view.page_scroll_handle(id).bounds(),
                    )
                })
                .expect("preferences window should be readable");
            let target = target
                .unwrap_or_else(|| panic!("{nav:?}: focused widget {focused} should be painted"));
            assert!(
                target.top() >= viewport.top() - px(0.5)
                    && target.bottom() <= viewport.bottom() + px(0.5),
                "{nav:?}: focused widget {focused} at {target:?} should sit inside viewport {viewport:?}"
            );
        }

        // One more step cycles back to the first page.
        cx.dispatch_keystroke(window.into(), Keystroke::parse("down").unwrap());
        cx.run_until_parked();
        assert_eq!(
            window
                .read_with(cx, |view, _| view.nav)
                .expect("preferences window should be readable"),
            PreferencesNav::Settings
        );
    }

    /// Collects the painted child bounds of every preference row on the image
    /// page, keyed by the row's stable debug key.
    fn image_row_children(
        cx: &mut TestAppContext,
        window: WindowHandle<PreferencesWindow>,
    ) -> Vec<(String, super::PreferenceRowChildren)> {
        window
            .read_with(cx, |view, _| {
                view.preference_row_children
                    .borrow()
                    .iter()
                    .map(|(key, bounds)| (key.clone(), *bounds))
                    .collect::<Vec<_>>()
            })
            .expect("preferences window should be readable")
    }

    fn image_row_child_bounds(
        children: &[(String, super::PreferenceRowChildren)],
        key: &str,
        state: &str,
    ) -> Bounds<Pixels> {
        children
            .iter()
            .find(|(candidate, _)| candidate == key)
            .map(|(_, bounds)| bounds.label)
            .unwrap_or_else(|| panic!("{state}: row key {key} should paint its bounds, got {children:?}"))
    }

    fn assert_image_row_bounds(
        cx: &mut TestAppContext,
        state: &str,
        window: WindowHandle<PreferencesWindow>,
        row_keys: &[&str],
        tab_keys: &[&str],
    ) {
        assert_eq!(
            row_keys.len(),
            tab_keys.len(),
            "{state}: row key list and tab-target list should stay aligned"
        );

        let children = image_row_children(cx, window);
        let find_row = |key: &str| -> super::PreferenceRowChildren {
            children
                .iter()
                .find(|(candidate, _)| candidate == key)
                .map(|(_, bounds)| *bounds)
                .unwrap_or_else(|| {
                    panic!("{state}: row key {key} should paint its bounds, got {children:?}")
                })
        };
        let find_child = |row_key: &str, child_name: &str| -> Bounds<Pixels> {
            let child_key = format!("{row_key}:{child_name}");
            children
                .iter()
                .find(|(candidate, _)| candidate == &child_key)
                .map(|(_, bounds)| bounds.label)
                .unwrap_or_else(|| {
                    panic!("{state}: row key {child_key} should paint its bounds, got {children:?}")
                })
        };
        let rows: Vec<(String, super::PreferenceRowChildren)> = row_keys
            .iter()
            .map(|key| ((*key).to_string(), find_row(key)))
            .collect();
        let row_frames: Vec<Bounds<Pixels>> = tab_keys
            .iter()
            .map(|key| {
                window
                    .read_with(cx, |view, _| view.tab_stops.borrow().get(*key).map(|stop| stop.bounds))
                    .expect("preferences window should be readable")
                    .unwrap_or_else(|| panic!("{state}: {key} should paint a tab stop"))
            })
            .collect();
        let viewport = window
            .read_with(cx, |view, _| {
                view.page_scroll_handle("preferences-image-scroll").bounds()
            })
            .expect("preferences window should be readable");
        let within_0_5 = |actual: Pixels, expected: Pixels| {
            actual >= expected - px(0.5) && actual <= expected + px(0.5)
        };

        let first_label_text_left = find_child(row_keys[0], "label-text").left();
        let first_control_inner_right = find_child(row_keys[0], "control-inner").right();
        for ((row_key, row), frame) in rows.iter().zip(row_frames.iter()) {
            let label_text = find_child(row_key, "label-text");
            let control_inner = find_child(row_key, "control-inner");

            assert!(
                within_0_5(label_text.left(), first_label_text_left),
                "{state}: {row_key}: label-text {label_text:?} should stay within 0.5px of the shared label-text left edge {expected:?}",
                expected = first_label_text_left
            );
            assert!(
                within_0_5(control_inner.right(), first_control_inner_right),
                "{state}: {row_key}: control-inner {control_inner:?} should stay within 0.5px of the shared control-inner right edge {expected:?}",
                expected = first_control_inner_right
            );
            assert!(
                control_inner.left() >= label_text.right() + px(IMAGE_ROW_GAP) - px(0.5),
                "{state}: {row_key}: control-inner {control_inner:?} should stay at least {gap}px right of label-text {label_text:?}",
                gap = IMAGE_ROW_GAP
            );
            assert!(
                label_text.left() >= row.label.left() - px(0.5)
                    && label_text.right() <= row.label.right() + px(0.5)
                    && label_text.top() >= row.label.top() - px(0.5)
                    && label_text.bottom() <= row.label.bottom() + px(0.5),
                "{state}: {row_key}: label-text {label_text:?} should stay inside label wrapper {label:?}",
                label = row.label
            );
            assert!(
                control_inner.left() >= row.control.left() - px(0.5)
                    && control_inner.right() <= row.control.right() + px(0.5)
                    && control_inner.top() >= row.control.top() - px(0.5)
                    && control_inner.bottom() <= row.control.bottom() + px(0.5),
                "{state}: {row_key}: control-inner {control_inner:?} should stay inside control wrapper {control:?}",
                control = row.control
            );
            for (child_name, bounds) in [
                ("row frame", *frame),
                ("label wrapper", row.label),
                ("control wrapper", row.control),
                ("label-text", label_text),
                ("control-inner", control_inner),
            ] {
                assert!(
                    bounds.left() >= viewport.left() - px(0.5)
                        && bounds.right() <= viewport.right() + px(0.5)
                        && bounds.top() >= viewport.top() - px(0.5)
                        && bounds.bottom() <= viewport.bottom() + px(0.5),
                    "{state}: {row_key}: {child_name} bounds {bounds:?} should stay inside the preferences-image-scroll viewport {viewport:?}"
                );
            }
        }
    }

    #[gpui::test]
    async fn preferences_image_dropdown_anchors_to_the_control_inner(
        cx: &mut TestAppContext,
    ) {
        init_preferences_test_app(cx);
        let window = open_image_page_with_size(
            cx,
            AppPreferences::default(),
            |_| {},
            gpui::size(px(900.0), px(800.0)),
        );
        redraw_preferences(cx, window);

        let children = image_row_children(cx, window);
        let _row = children
            .iter()
            .find(|(key, _)| key == "preference-row:image-paste-behavior")
            .map(|(_, bounds)| *bounds)
            .unwrap_or_else(|| {
                panic!(
                    "image-dropdown-anchor: row key preference-row:image-paste-behavior should paint its bounds, got {children:?}"
                )
            });
        let label = image_row_child_bounds(
            &children,
            "preference-row:image-paste-behavior:label-text",
            "image-dropdown-anchor",
        );
        let control_inner = image_row_child_bounds(
            &children,
            "preference-row:image-paste-behavior:control-inner",
            "image-dropdown-anchor",
        );
        let row_frame = window
            .read_with(cx, |view, _| {
                view.tab_stops
                    .borrow()
                    .get("prefs-tab-image-paste-action")
                    .map(|stop| stop.bounds)
            })
            .expect("preferences window should be readable")
            .unwrap_or_else(|| {
                panic!(
                    "image-dropdown-anchor: prefs-tab-image-paste-action should paint a row frame, got {children:?}"
                )
            });
        let trigger = window
            .read_with(cx, |view, _| {
                view.dropdown_trigger_bounds.borrow()[super::DropdownSlot::Image.index()]
            })
            .expect("preferences window should be readable")
            .unwrap_or_else(|| {
                panic!(
                    "image-dropdown-anchor: DropdownSlot::Image should record a trigger bound, got {children:?}"
                )
            });
        let within_0_5 = |actual: Pixels, expected: Pixels| {
            actual >= expected - px(0.5) && actual <= expected + px(0.5)
        };

        for (edge, actual, expected) in [
            ("left", trigger.left(), control_inner.left()),
            ("right", trigger.right(), control_inner.right()),
            ("top", trigger.top(), control_inner.top()),
            ("bottom", trigger.bottom(), control_inner.bottom()),
        ] {
            assert!(
                within_0_5(actual, expected),
                "image-dropdown-anchor: preference-row:image-paste-behavior {edge} edge mismatch: trigger {trigger:?} vs control-inner {control_inner:?}"
            );
        }
        assert!(
            trigger.left() >= label.right() + px(IMAGE_ROW_GAP) - px(0.5),
            "image-dropdown-anchor: preference-row:image-paste-behavior trigger {trigger:?} should start at least {gap}px after label wrapper {label:?}",
            gap = IMAGE_ROW_GAP
        );
        assert!(
            trigger.size.width < row_frame.size.width,
            "image-dropdown-anchor: preference-row:image-paste-behavior trigger width {trigger_width:?} should be strictly smaller than the row frame width {row_width:?}",
            trigger_width = trigger.size.width,
            row_width = row_frame.size.width
        );

        window
            .update(cx, |view, window, cx| {
                view.toggle_image_dropdown(&ClickEvent::default(), window, cx)
            })
            .expect("preferences window should be updateable");
        redraw_preferences(cx, window);

        let overlay = window
            .read_with(cx, |view, _| view.page_scroll_handle(ScrollRegion::Dropdown.id()).bounds())
            .expect("preferences window should be readable");
        let viewport = window
            .update(cx, |_, window, _| window.viewport_size())
            .expect("preferences window should be updateable");
        let viewport_width = viewport.width.as_f32();
        let viewport_height = viewport.height.as_f32();
        let expected_width = trigger
            .size
            .width
            .as_f32()
            .clamp(super::DROPDOWN_PANEL_MIN_WIDTH, viewport_width - 2.0 * super::DROPDOWN_PANEL_MARGIN);
        let expected_left = trigger.origin.x.as_f32();
        assert!(
            within_0_5(overlay.left(), px(expected_left)),
            "image-dropdown-anchor: dropdown overlay left edge {overlay_left:?} should follow the trigger-left placement {expected_left:.2}px derived from control-inner {control_inner:?}, got overlay {overlay:?}",
            overlay_left = overlay.left()
        );
        assert!(
            overlay.left() > row_frame.left(),
            "image-dropdown-anchor: dropdown overlay left edge {overlay_left:?} should be derived from the button, not the row frame {row_left:?}; trigger {trigger:?}, control-inner {control_inner:?}, overlay {overlay:?}",
            overlay_left = overlay.left(),
            row_left = row_frame.left(),
        );
        assert!(
            within_0_5(overlay.size.width, px(expected_width)),
            "image-dropdown-anchor: dropdown overlay width {overlay_width:?} should clamp from the trigger width {trigger_width:?}, not the row width {row_width:?}, expected {expected_width:.2}px, got overlay {overlay:?}",
            trigger_width = trigger.size.width,
            row_width = row_frame.size.width,
            overlay_width = overlay.size.width,
        );
        assert!(
            overlay.left() >= px(0.0) - px(0.5)
                && overlay.top() >= px(0.0) - px(0.5)
                && overlay.right() <= px(viewport_width) + px(0.5)
                && overlay.bottom() <= px(viewport_height) + px(0.5),
            "image-dropdown-anchor: dropdown overlay {overlay:?} should stay inside the window viewport {viewport_width:.2}x{viewport_height:.2}px"
        );
        assert!(
            overlay.size.width < row_frame.size.width,
            "image-dropdown-anchor: dropdown overlay width {overlay_width:?} should stay narrower than the row frame width {row_width:?}",
            overlay_width = overlay.size.width,
            row_width = row_frame.size.width,
        );

        window
            .update(cx, |view, window, cx| {
                view.toggle_image_dropdown(&ClickEvent::default(), window, cx)
            })
            .expect("preferences window should be updateable");
        redraw_preferences(cx, window);
        assert!(
            !window
                .read_with(cx, |view, _| view.image_dropdown_open)
                .expect("preferences window should be readable"),
            "image-dropdown-anchor: dropdown should close again after the second toggle"
        );
    }

    #[gpui::test]
    async fn preferences_image_dropdown_follows_resized_trigger(
        cx: &mut TestAppContext,
    ) {
        let window = open_image_page_events_only(
            cx,
            AppPreferences {
                image_paste_behavior: ImagePasteBehavior::None,
                ..AppPreferences::default()
            },
            |_| {},
            gpui::size(px(900.0), px(800.0)),
        );
        assert_eq!(
            nav_of(cx, window),
            PreferencesNav::Image,
            "image-dropdown-resize: Image page should be active after opening the preferences window"
        );
        cx.run_until_parked();
        cx.run_until_parked();

        let children = image_row_children(cx, window);
        let label = image_row_child_bounds(
            &children,
            "preference-row:image-paste-behavior:label-text",
            "image-dropdown-resize",
        );
        let control_inner = image_row_child_bounds(
            &children,
            "preference-row:image-paste-behavior:control-inner",
            "image-dropdown-resize",
        );
        let row_frame = window
            .read_with(cx, |view, _| {
                view.tab_stops
                    .borrow()
                    .get("prefs-tab-image-paste-action")
                    .map(|stop| stop.bounds)
            })
            .expect("preferences window should be readable")
            .unwrap_or_else(|| {
                panic!(
                    "image-dropdown-resize: prefs-tab-image-paste-action should paint a row frame, got {children:?}"
                )
            });
        let initial_trigger = window
            .read_with(cx, |view, _| {
                view.dropdown_trigger_bounds.borrow()[super::DropdownSlot::Image.index()]
            })
            .expect("preferences window should be readable")
            .unwrap_or_else(|| {
                panic!(
                    "image-dropdown-resize: DropdownSlot::Image should record a trigger bound, got {children:?}"
                )
            });
        let within_0_5 = |actual: Pixels, expected: Pixels| {
            actual >= expected - px(0.5) && actual <= expected + px(0.5)
        };

        for (edge, actual, expected) in [
            ("left", initial_trigger.left(), control_inner.left()),
            ("right", initial_trigger.right(), control_inner.right()),
            ("top", initial_trigger.top(), control_inner.top()),
            ("bottom", initial_trigger.bottom(), control_inner.bottom()),
        ] {
            assert!(
                within_0_5(actual, expected),
                "image-dropdown-resize: preference-row:image-paste-behavior {edge} edge mismatch before resize: trigger {initial_trigger:?} vs control-inner {control_inner:?}"
            );
        }
        assert!(
            initial_trigger.left() >= label.right() + px(IMAGE_ROW_GAP) - px(0.5),
            "image-dropdown-resize: preference-row:image-paste-behavior trigger {initial_trigger:?} should start at least {gap}px after label wrapper {label:?}",
            gap = IMAGE_ROW_GAP
        );
        assert!(
            initial_trigger.size.width < row_frame.size.width,
            "image-dropdown-resize: preference-row:image-paste-behavior trigger width {trigger_width:?} should be strictly smaller than the row frame width {row_width:?} before resize",
            trigger_width = initial_trigger.size.width,
            row_width = row_frame.size.width
        );

        window
            .update(cx, |view, window, cx| {
                view.toggle_image_dropdown(&ClickEvent::default(), window, cx)
            })
            .expect("preferences window should be updateable");
        cx.run_until_parked();
        cx.run_until_parked();

        let theme = cx.update(|cx| cx.global::<ThemeManager>().current().clone());
        let border = f32::from(theme.dimensions.dialog_border_width);
        let row_count = super::IMAGE_PASTE_OPTIONS.len() as f32;
        let list_height = row_count * super::DROPDOWN_ROW_HEIGHT
            + (row_count - 1.0).max(0.0) * super::DROPDOWN_ROW_GAP;
        let panel_height = list_height + super::DROPDOWN_PANEL_PADDING * 2.0 + border * 2.0;
        let initial_viewport = window
            .update(cx, |_, window, _| window.viewport_size())
            .expect("preferences window should be updateable");
        let initial_viewport_width = initial_viewport.width.as_f32();
        let initial_viewport_height = initial_viewport.height.as_f32();
        let initial_overlay = window
            .read_with(cx, |view, _| view.page_scroll_handle(ScrollRegion::Dropdown.id()).bounds())
            .expect("preferences window should be readable");
        let initial_top_inset = window
            .update(cx, |_, window, _| {
                super::custom_titlebar_height(window, &theme.dimensions) + super::DROPDOWN_PANEL_MARGIN
            })
            .expect("preferences window should be updateable");
        let initial_placement = dropdown_panel_placement(
            initial_trigger,
            panel_height,
            initial_viewport_width,
            initial_viewport_height,
            initial_top_inset,
        );
        let initial_expected_top = if initial_placement.above {
            px(initial_viewport_height - initial_placement.offset - initial_overlay.size.height.as_f32())
        } else {
            px(initial_placement.offset)
        };
        assert!(
            within_0_5(initial_overlay.left(), px(initial_placement.left)),
            "image-dropdown-resize: initial dropdown overlay left edge {overlay_left:?} should match dropdown_panel_placement for trigger {initial_trigger:?} and viewport {viewport_width:.2}x{viewport_height:.2}px, got overlay {initial_overlay:?}",
            overlay_left = initial_overlay.left(),
            viewport_width = initial_viewport_width,
            viewport_height = initial_viewport_height,
        );
        assert!(
            within_0_5(initial_overlay.size.width, px(initial_placement.width)),
            "image-dropdown-resize: initial dropdown overlay width {overlay_width:?} should match dropdown_panel_placement width {expected_width:.2}px for trigger {initial_trigger:?} and viewport {viewport_width:.2}x{viewport_height:.2}px, got overlay {initial_overlay:?}",
            overlay_width = initial_overlay.size.width,
            expected_width = initial_placement.width,
            viewport_width = initial_viewport_width,
            viewport_height = initial_viewport_height,
        );
        assert!(
            within_0_5(initial_overlay.top(), initial_expected_top),
            "image-dropdown-resize: initial dropdown overlay top edge {overlay_top:?} should match placement top {expected_top:.2}px for trigger {initial_trigger:?} and viewport {viewport_width:.2}x{viewport_height:.2}px, got overlay {initial_overlay:?}",
            overlay_top = initial_overlay.top(),
            expected_top = initial_expected_top.as_f32(),
            viewport_width = initial_viewport_width,
            viewport_height = initial_viewport_height,
        );
        assert!(
            initial_overlay.left() >= px(0.0) - px(0.5)
                && initial_overlay.top() >= px(0.0) - px(0.5)
                && initial_overlay.right() <= px(initial_viewport_width) + px(0.5)
                && initial_overlay.bottom() <= px(initial_viewport_height) + px(0.5),
            "image-dropdown-resize: initial dropdown overlay {initial_overlay:?} should stay inside the window viewport {initial_viewport_width:.2}x{initial_viewport_height:.2}px"
        );

        // Drive the resize entirely through backend/application-requested frames: no frame is
        // drawn or refreshed manually here, and the test depends on the production
        // trigger-bounds notification to schedule the follow-up paint.
        cx.simulate_window_resize(window.into(), gpui::size(px(900.0), px(420.0)));
        cx.run_until_parked();
        cx.run_until_parked();

        let resized_viewport = window
            .update(cx, |_, window, _| window.viewport_size())
            .expect("preferences window should be updateable");
        let resized_viewport_width = resized_viewport.width.as_f32();
        let resized_viewport_height = resized_viewport.height.as_f32();
        let resized_trigger = window
            .read_with(cx, |view, _| {
                view.dropdown_trigger_bounds.borrow()[super::DropdownSlot::Image.index()]
            })
            .expect("preferences window should be readable")
            .unwrap_or_else(|| {
                panic!(
                    "image-dropdown-resize: DropdownSlot::Image should still record a trigger bound after resize, got initial trigger {initial_trigger:?}"
                )
            });
        let trigger_left_delta = (resized_trigger.left().as_f32() - initial_trigger.left().as_f32()).abs();
        let trigger_top_delta = (resized_trigger.top().as_f32() - initial_trigger.top().as_f32()).abs();
        assert!(
            trigger_left_delta > 0.5 || trigger_top_delta > 0.5,
            "image-dropdown-resize: trigger bounds should move after resizing the window from {initial_width:.2}x{initial_height:.2}px to {resized_width:.2}x{resized_height:.2}px; old trigger {old_trigger:?}, new trigger {new_trigger:?}, left delta {left_delta:.3}px, top delta {top_delta:.3}px",
            initial_width = initial_viewport_width,
            initial_height = initial_viewport_height,
            resized_width = resized_viewport_width,
            resized_height = resized_viewport_height,
            old_trigger = initial_trigger,
            new_trigger = resized_trigger,
            left_delta = trigger_left_delta,
            top_delta = trigger_top_delta,
        );
        let resized_overlay = window
            .read_with(cx, |view, _| view.page_scroll_handle(ScrollRegion::Dropdown.id()).bounds())
            .expect("preferences window should be readable");
        let resized_top_inset = window
            .update(cx, |_, window, _| {
                super::custom_titlebar_height(window, &theme.dimensions) + super::DROPDOWN_PANEL_MARGIN
            })
            .expect("preferences window should be updateable");
        let resized_placement = dropdown_panel_placement(
            resized_trigger,
            panel_height,
            resized_viewport_width,
            resized_viewport_height,
            resized_top_inset,
        );
        let resized_old_placement = dropdown_panel_placement(
            initial_trigger,
            panel_height,
            resized_viewport_width,
            resized_viewport_height,
            resized_top_inset,
        );
        let resized_expected_top = if resized_placement.above {
            px(resized_viewport_height - resized_placement.offset - resized_overlay.size.height.as_f32())
        } else {
            px(resized_placement.offset)
        };
        let resized_old_expected_top = if resized_old_placement.above {
            px(
                resized_viewport_height - resized_old_placement.offset - resized_overlay.size.height.as_f32(),
            )
        } else {
            px(resized_old_placement.offset)
        };
        assert!(
            (resized_placement.left - resized_old_placement.left).abs() > 0.5
                || (resized_expected_top.as_f32() - resized_old_expected_top.as_f32()).abs() > 0.5
                || (resized_placement.width - resized_old_placement.width).abs() > 0.5,
            "image-dropdown-resize: dropdown placement should change after resize; old left {old_left:.2}px top {old_top:.2}px width {old_width:.2}px vs new left {new_left:.2}px top {new_top:.2}px width {new_width:.2}px in resized viewport {viewport_width:.2}x{viewport_height:.2}px",
            old_left = resized_old_placement.left,
            old_top = resized_old_expected_top.as_f32(),
            old_width = resized_old_placement.width,
            new_left = resized_placement.left,
            new_top = resized_expected_top.as_f32(),
            new_width = resized_placement.width,
            viewport_width = resized_viewport_width,
            viewport_height = resized_viewport_height,
        );
        assert!(
            within_0_5(resized_overlay.left(), px(resized_placement.left)),
            "image-dropdown-resize: resized dropdown overlay left edge {overlay_left:?} should match dropdown_panel_placement for new trigger {new_trigger:?} and viewport {viewport_width:.2}x{viewport_height:.2}px, got overlay {resized_overlay:?}",
            overlay_left = resized_overlay.left(),
            new_trigger = resized_trigger,
            viewport_width = resized_viewport_width,
            viewport_height = resized_viewport_height,
        );
        assert!(
            within_0_5(resized_overlay.size.width, px(resized_placement.width)),
            "image-dropdown-resize: resized dropdown overlay width {overlay_width:?} should match dropdown_panel_placement width {expected_width:.2}px for new trigger {new_trigger:?} and viewport {viewport_width:.2}x{viewport_height:.2}px, got overlay {resized_overlay:?}",
            overlay_width = resized_overlay.size.width,
            expected_width = resized_placement.width,
            new_trigger = resized_trigger,
            viewport_width = resized_viewport_width,
            viewport_height = resized_viewport_height,
        );
        assert!(
            within_0_5(resized_overlay.top(), resized_expected_top),
            "image-dropdown-resize: resized dropdown overlay top edge {overlay_top:?} should match placement top {expected_top:.2}px for new trigger {new_trigger:?} and viewport {viewport_width:.2}x{viewport_height:.2}px, got overlay {resized_overlay:?}",
            overlay_top = resized_overlay.top(),
            expected_top = resized_expected_top.as_f32(),
            new_trigger = resized_trigger,
            viewport_width = resized_viewport_width,
            viewport_height = resized_viewport_height,
        );
        assert!(
            !within_0_5(resized_overlay.left(), px(resized_old_placement.left))
                || !within_0_5(resized_overlay.size.width, px(resized_old_placement.width))
                || !within_0_5(resized_overlay.top(), resized_old_expected_top),
            "image-dropdown-resize: resized dropdown overlay {resized_overlay:?} should not still match the old trigger placement left {old_left:.2}px top {old_top:.2}px width {old_width:.2}px; new trigger placement left {new_left:.2}px top {new_top:.2}px width {new_width:.2}px, resized viewport {viewport_width:.2}x{viewport_height:.2}px",
            old_left = resized_old_placement.left,
            old_top = resized_old_expected_top.as_f32(),
            old_width = resized_old_placement.width,
            new_left = resized_placement.left,
            new_top = resized_expected_top.as_f32(),
            new_width = resized_placement.width,
            viewport_width = resized_viewport_width,
            viewport_height = resized_viewport_height,
        );
        assert!(
            resized_overlay.left() >= px(0.0) - px(0.5)
                && resized_overlay.top() >= px(0.0) - px(0.5)
                && resized_overlay.right() <= px(resized_viewport_width) + px(0.5)
                && resized_overlay.bottom() <= px(resized_viewport_height) + px(0.5),
            "image-dropdown-resize: resized dropdown overlay {resized_overlay:?} should stay inside the resized window viewport {resized_viewport_width:.2}x{resized_viewport_height:.2}px"
        );
        assert!(
            (resized_overlay.left().as_f32() - initial_overlay.left().as_f32()).abs() > 0.5
                || (resized_overlay.top().as_f32() - initial_overlay.top().as_f32()).abs() > 0.5,
            "image-dropdown-resize: dropdown anchor should change after resize; old overlay {initial_overlay:?}, new overlay {resized_overlay:?}, left delta {left_delta:.3}px, top delta {top_delta:.3}px",
            left_delta = (resized_overlay.left().as_f32() - initial_overlay.left().as_f32()).abs(),
            top_delta = (resized_overlay.top().as_f32() - initial_overlay.top().as_f32()).abs(),
        );

        window
            .update(cx, |view, window, cx| {
                view.toggle_image_dropdown(&ClickEvent::default(), window, cx)
            })
            .expect("preferences window should be updateable");
        cx.run_until_parked();
        cx.run_until_parked();
        assert!(
            !window
                .read_with(cx, |view, _| view.image_dropdown_open)
                .expect("preferences window should be readable"),
            "image-dropdown-resize: dropdown should close again after the second toggle"
        );
    }

    #[gpui::test]
    async fn preferences_image_rows_measure_labels_with_the_configured_ui_font(
        cx: &mut TestAppContext,
    ) {
        init_preferences_test_app(cx);
        let theme = cx.update(|cx| cx.global::<ThemeManager>().current().clone());
        let fonts = FontPreferences {
            ui_stack: "Arial".into(),
            ..FontPreferences::default()
        };
        cx.update(|cx| {
            FontSettings::update(cx, fonts.clone())
                .expect("configured UI font should resolve during the test")
        });
        let ui_font = cx.update(|cx| FontSettings::ui_font(cx));

        let window = open_image_page_with_size(
            cx,
            AppPreferences {
                image_paste_behavior: ImagePasteBehavior::CopyToNamedAssetsFolder,
                fonts,
                ..AppPreferences::default()
            },
            |_| {},
            gpui::size(px(2000.0), px(900.0)),
        );
        redraw_preferences(cx, window);

        let strings = cx.update(|cx| cx.global::<I18nManager>().strings().clone());
        let row_specs = [
            (
                "preference-row:image-paste-behavior",
                strings.preferences_image_paste_behavior.clone(),
                "preference-row:image-paste-behavior:label-text",
                "preference-row:image-paste-behavior:control-inner",
                "prefs-tab-image-paste-action",
            ),
            (
                "preference-row:switch:Reveal image source on click",
                strings.preferences_reveal_image_source_on_click.clone(),
                "preference-row:switch:Reveal image source on click:label-text",
                "preference-row:switch:Reveal image source on click:control-inner",
                "prefs-tab-image-reveal-on-click",
            ),
            (
                "preference-row:switch:Reveal Markdown source on double-click",
                strings.preferences_reveal_diagram_source_on_double_click.clone(),
                "preference-row:switch:Reveal Markdown source on double-click:label-text",
                "preference-row:switch:Reveal Markdown source on double-click:control-inner",
                "prefs-tab-image-reveal-diagram-source",
            ),
        ];
        let children = image_row_children(cx, window);
        let find_row = |key: &str| -> super::PreferenceRowChildren {
            children
                .iter()
                .find(|(candidate, _)| candidate == key)
                .map(|(_, bounds)| *bounds)
                .unwrap_or_else(|| {
                    panic!(
                        "image-font: row key {key} should paint its bounds, got {children:?}"
                    )
                })
        };
        let viewport = window
            .read_with(cx, |view, _| view.page_scroll_handle("preferences-image-scroll").bounds())
            .expect("preferences window should be readable");
        let row = find_row("preference-row:image-paste-behavior");
        let _row_frame = window
            .read_with(cx, |view, _| {
                view.tab_stops
                    .borrow()
                    .get("prefs-tab-image-paste-action")
                    .map(|stop| stop.bounds)
            })
            .expect("preferences window should be readable")
            .unwrap_or_else(|| {
                panic!(
                    "image-font: prefs-tab-image-paste-action should paint a row frame, got {children:?}"
                )
            });
        let option_labels = PreferencesWindow::image_paste_option_labels(&strings);
        let mut max_label_advance = 0.0_f32;
        for option_label in option_labels {
            let advance = window
                .update(cx, |_, window, _| {
                    PreferencesWindow::text_advance_width(&option_label, window, &theme, &ui_font)
                })
                .expect("preferences window should be updateable");
            max_label_advance = max_label_advance.max(advance);
        }
        let selected_label = PreferencesWindow::image_paste_behavior_label(
            ImagePasteBehavior::CopyToNamedAssetsFolder,
            &strings,
        );
        let selected_advance = window
            .update(cx, |_, window, _| {
                PreferencesWindow::text_advance_width(&selected_label, window, &theme, &ui_font)
            })
            .expect("preferences window should be updateable");
        let widest_trigger = max_label_advance
            + 2.0 * IMAGE_TRIGGER_PADDING_X
            + IMAGE_TRIGGER_GAP
            + IMAGE_TRIGGER_CARET_WIDTH
            + 2.0 * theme.dimensions.dialog_border_width;
        let expected_control_width = widest_trigger
            .clamp(IMAGE_CONTROL_MIN_WIDTH, IMAGE_CONTROL_MAX_WIDTH);
        // If font-family differences collapse to the same shaped width on this backend,
        // this still catches regressions where the page falls back to window.text_style().font().
        assert!(
            row.control.size.width >= px(expected_control_width) - px(0.5)
                && row.control.size.width <= px(expected_control_width) + px(0.5),
            "image-font: preference-row:image-paste-behavior control wrapper width {control_width:?} should match the trigger budget recomputed with FontSettings::ui_font(cx), expected {expected_control_width:.2}px from selected label advance {selected_advance:.2}px and widest label advance {max_label_advance:.2}px",
            control_width = row.control.size.width,
        );

        for (row_key, label, label_text_key, control_inner_key, tab_key) in row_specs {
            let row = find_row(row_key);
            let label_text = image_row_child_bounds(&children, label_text_key, "image-font");
            let control_inner = image_row_child_bounds(&children, control_inner_key, "image-font");
            let advance = window
                .update(cx, |_, window, _| {
                    PreferencesWindow::text_advance_width(&label, window, &theme, &ui_font)
                })
                .expect("preferences window should be updateable");
            assert!(
                row.label.size.width >= px(advance) - px(0.5),
                "image-font: {row_key} label wrapper width {label_width:?} should be at least the measured advance {advance:.2}px from FontSettings::ui_font(cx)",
                label_width = row.label.size.width,
            );
            assert!(
                label_text.left() >= row.label.left() - px(0.5)
                    && label_text.right() <= row.label.right() + px(0.5)
                    && label_text.top() >= row.label.top() - px(0.5)
                    && label_text.bottom() <= row.label.bottom() + px(0.5),
                "image-font: {row_key} label-text {label_text:?} should paint inside label wrapper {label:?}",
                label = row.label
            );
            assert!(
                control_inner.left() >= row.control.left() - px(0.5)
                    && control_inner.right() <= row.control.right() + px(0.5)
                    && control_inner.top() >= row.control.top() - px(0.5)
                    && control_inner.bottom() <= row.control.bottom() + px(0.5),
                "image-font: {row_key} control-inner {control_inner:?} should paint inside control wrapper {control:?}",
                control = row.control
            );
            assert!(
                control_inner.left() >= viewport.left() - px(0.5)
                    && control_inner.right() <= viewport.right() + px(0.5)
                    && control_inner.top() >= viewport.top() - px(0.5)
                    && control_inner.bottom() <= viewport.bottom() + px(0.5),
                "image-font: {row_key} control-inner {control_inner:?} should stay inside the preferences-image-scroll viewport {viewport:?}"
            );
            let row_frame = window
                .read_with(cx, |view, _| {
                    view.tab_stops.borrow().get(tab_key).map(|stop| stop.bounds)
                })
                .expect("preferences window should be readable")
                .unwrap_or_else(|| panic!("image-font: {tab_key} should paint a row frame"));
            assert!(
                control_inner.left() >= row_frame.left() - px(0.5)
                    && control_inner.right() <= row_frame.right() + px(0.5)
                    && control_inner.top() >= row_frame.top() - px(0.5)
                    && control_inner.bottom() <= row_frame.bottom() + px(0.5),
                "image-font: {row_key} control-inner {control_inner:?} should stay inside tab stop frame {row_frame:?}"
            );
        }

        // If the shaping stack ignores font-family differences on this platform,
        // this still exercises the plumbing that must read FontSettings::ui_font(cx).
        assert!(
            selected_advance > 0.0,
            "image-font: selected built-in label should measure to a positive width with FontSettings::ui_font(cx), got {selected_advance:?}"
        );
    }

    /// Painted child bounds of the image rows must share one label-text column
    /// and one right-aligned control-inner column, keep the 16px gap, and stay
    /// inside the fixed row width.
    #[gpui::test]
    async fn preferences_image_rows_align_children(cx: &mut TestAppContext) {
        init_preferences_test_app(cx);

        for behavior in [
            ImagePasteBehavior::None,
            ImagePasteBehavior::CopyToNamedAssetsFolder,
            ImagePasteBehavior::UsePicGo,
        ] {
            let state = format!("{behavior:?}");
            let window = open_image_page_with_size(
                cx,
                AppPreferences {
                    image_paste_behavior: behavior,
                    ..AppPreferences::default()
                },
                |_| {},
                gpui::size(px(960.0), px(600.0)),
            );
            let strings = cx.update(|cx| cx.global::<I18nManager>().strings().clone());
            let mut row_keys = vec![
                "preference-row:image-paste-behavior",
                "preference-row:switch:Reveal image source on click",
                "preference-row:switch:Reveal Markdown source on double-click",
            ];
            let mut tab_keys = vec![
                "prefs-tab-image-paste-action",
                "prefs-tab-image-reveal-on-click",
                "prefs-tab-image-reveal-diagram-source",
            ];
            if behavior == ImagePasteBehavior::UsePicGo {
                row_keys.insert(0, "preference-row:image-picgo-url");
                tab_keys.insert(0, "prefs-tab-image-picgo-url");
            }

            assert_image_row_bounds(cx, &state, window, &row_keys, &tab_keys);
        }
    }

    #[gpui::test]
    async fn preferences_image_page_center_matches_editor_and_scrolls_full_content(
        cx: &mut TestAppContext,
    ) {
        init_preferences_test_app(cx);

        let image_window = open_image_page_with_size(
            cx,
            AppPreferences {
                image_paste_behavior: ImagePasteBehavior::None,
                ..AppPreferences::default()
            },
            |_| {},
            gpui::size(px(900.0), px(800.0)),
        );
        redraw_preferences(cx, image_window);
        assert_eq!(nav_of(cx, image_window), PreferencesNav::Image);

        let image_rows = image_row_children(cx, image_window);
        for row_key in [
            "preference-row:image-paste-behavior",
            "preference-row:switch:Reveal image source on click",
            "preference-row:switch:Reveal Markdown source on double-click",
        ] {
            assert!(
                image_rows.iter().any(|(key, _)| key == row_key),
                "Image panel: row key {row_key} should paint its bounds, got {image_rows:?}"
            );
        }

        let image_row_frames: Vec<Bounds<Pixels>> = [
            "prefs-tab-image-paste-action",
            "prefs-tab-image-reveal-on-click",
            "prefs-tab-image-reveal-diagram-source",
        ]
        .into_iter()
        .map(|key| {
            image_window
                .read_with(cx, |view, _| {
                    view.tab_stops.borrow().get(key).map(|stop| stop.bounds)
                })
                .expect("preferences window should be readable")
                .unwrap_or_else(|| {
                    panic!(
                        "Image panel: tab key {key} should paint a row frame, got {:?}",
                        image_row_children(cx, image_window)
                    )
                })
        })
        .collect();
        let (image_pane_bounds, _image_handle_max_offset) = image_window
            .read_with(cx, |view, _| {
                let handle = view.page_scroll_handle("preferences-image-scroll");
                (handle.bounds(), handle.max_offset())
            })
            .expect("preferences window should be readable");
        let image_first_row = image_row_frames.first().copied().unwrap();
        let image_last_row = image_row_frames.last().copied().unwrap();
        let image_top_gap = image_first_row.top().as_f32() - image_pane_bounds.top().as_f32();
        let image_bottom_gap =
            image_pane_bounds.bottom().as_f32() - image_last_row.bottom().as_f32();
        let image_group_center =
            (image_first_row.top().as_f32() + image_last_row.bottom().as_f32()) / 2.0;
        let image_pane_center =
            (image_pane_bounds.top().as_f32() + image_pane_bounds.bottom().as_f32()) / 2.0;
        let image_center_delta = image_group_center - image_pane_center;
        assert!(
            image_center_delta.abs() <= 2.0,
            "Image panel preferences-image-scroll center mismatch: pane {image_pane_bounds:?}, first row {image_first_row:?}, last row {image_last_row:?}, group center {image_group_center:.2}px, pane center {image_pane_center:.2}px, delta {image_center_delta:.2}px"
        );
        assert!(
            (image_top_gap - image_bottom_gap).abs() <= 2.0,
            "Image panel preferences-image-scroll gap mismatch: pane {image_pane_bounds:?}, first row {image_first_row:?}, last row {image_last_row:?}, top gap {image_top_gap:.2}px, bottom gap {image_bottom_gap:.2}px, delta {:.2}px",
            image_top_gap - image_bottom_gap
        );

        focus_page_from_list(cx, image_window, 4);
        assert_eq!(nav_of(cx, image_window), PreferencesNav::Editor);
        redraw_preferences(cx, image_window);

        let editor_rows = image_row_children(cx, image_window);
        let strings = cx.update(|cx| cx.global::<I18nManager>().strings().clone());
        for row_key in [
            format!(
                "preference-row:switch:{}",
                strings.preferences_reveal_source_on_focus
            ),
            "preference-row:switch:Show table headers".to_string(),
            "preference-row:switch:Edit tables as Markdown".to_string(),
        ] {
            assert!(
                editor_rows.iter().any(|(key, _)| *key == row_key),
                "Editor panel: row key {row_key} should paint its bounds, got {editor_rows:?}"
            );
        }

        let editor_row_frames: Vec<Bounds<Pixels>> = [
            "prefs-tab-editor-reveal-source-on-focus",
            "prefs-tab-editor-show-table-headers",
            "prefs-tab-editor-tables-as-markdown",
        ]
        .into_iter()
        .map(|key| {
            image_window
                .read_with(cx, |view, _| {
                    view.tab_stops.borrow().get(key).map(|stop| stop.bounds)
                })
                .expect("preferences window should be readable")
                .unwrap_or_else(|| {
                    panic!(
                        "Editor panel: tab key {key} should paint a row frame, got {:?}",
                        image_row_children(cx, image_window)
                    )
                })
        })
        .collect();
        let (editor_pane_bounds, _) = image_window
            .read_with(cx, |view, _| {
                let handle = view.page_scroll_handle("preferences-editor-scroll");
                (handle.bounds(), handle.max_offset())
            })
            .expect("preferences window should be readable");
        let editor_first_row = editor_row_frames.first().copied().unwrap();
        let editor_last_row = editor_row_frames.last().copied().unwrap();
        let editor_top_gap = editor_first_row.top().as_f32() - editor_pane_bounds.top().as_f32();
        let editor_bottom_gap =
            editor_pane_bounds.bottom().as_f32() - editor_last_row.bottom().as_f32();
        let editor_group_center =
            (editor_first_row.top().as_f32() + editor_last_row.bottom().as_f32()) / 2.0;
        let editor_pane_center =
            (editor_pane_bounds.top().as_f32() + editor_pane_bounds.bottom().as_f32()) / 2.0;
        let editor_center_delta = editor_group_center - editor_pane_center;
        assert!(
            editor_center_delta.abs() <= 2.0,
            "Editor panel preferences-editor-scroll center mismatch: pane {editor_pane_bounds:?}, first row {editor_first_row:?}, last row {editor_last_row:?}, group center {editor_group_center:.2}px, pane center {editor_pane_center:.2}px, delta {editor_center_delta:.2}px"
        );
        assert!(
            (editor_top_gap - editor_bottom_gap).abs() <= 2.0,
            "Editor panel preferences-editor-scroll gap mismatch: pane {editor_pane_bounds:?}, first row {editor_first_row:?}, last row {editor_last_row:?}, top gap {editor_top_gap:.2}px, bottom gap {editor_bottom_gap:.2}px, delta {:.2}px",
            editor_top_gap - editor_bottom_gap
        );

        assert!(
            (image_center_delta - editor_center_delta).abs() <= 2.0,
            "Image panel preferences-image-scroll center offset {image_center_delta:.2}px should match Editor panel preferences-editor-scroll center offset {editor_center_delta:.2}px within 2px; image pane {image_pane_bounds:?}, editor pane {editor_pane_bounds:?}, delta {:.2}px",
            image_center_delta - editor_center_delta
        );

        let short_window = open_image_page_with_size(
            cx,
            AppPreferences {
                image_paste_behavior: ImagePasteBehavior::UsePicGo,
                ..AppPreferences::default()
            },
            |_| {},
            gpui::size(px(720.0), px(360.0)),
        );
        redraw_preferences(cx, short_window);
        assert_eq!(nav_of(cx, short_window), PreferencesNav::Image);

        let short_state = "Image short viewport preferences-image-scroll";
        let short_handle = short_window
            .read_with(cx, |view, _| view.page_scroll_handle("preferences-image-scroll"))
            .expect("preferences window should be readable");

        short_handle.set_offset(gpui::point(px(0.0), px(0.0)));
        redraw_preferences(cx, short_window);

        let short_rows_at_top = image_row_children(cx, short_window);
        for row_key in [
            "preference-row:image-picgo-url",
            "preference-row:image-paste-behavior",
            "preference-row:switch:Reveal image source on click",
            "preference-row:switch:Reveal Markdown source on double-click",
        ] {
            assert!(
                short_rows_at_top.iter().any(|(key, _)| key == row_key),
                "{short_state}: row key {row_key} should paint its bounds, got {short_rows_at_top:?}"
            );
        }

        let short_pane_bounds = short_window
            .read_with(cx, |view, _| {
                let handle = view.page_scroll_handle("preferences-image-scroll");
                handle.bounds()
            })
            .expect("preferences window should be readable");
        let short_first_row = short_window
            .read_with(cx, |view, _| {
                view.tab_stops
                    .borrow()
                    .get("prefs-tab-image-picgo-url")
                    .map(|stop| stop.bounds)
            })
            .expect("preferences window should be readable")
            .unwrap_or_else(|| {
                panic!(
                    "{short_state}: prefs-tab-image-picgo-url should paint a row frame, got {short_rows_at_top:?}"
                )
            });
        assert!(
            short_first_row.top().as_f32() >= short_pane_bounds.top().as_f32() - 0.5
                && short_first_row.bottom().as_f32() <= short_pane_bounds.bottom().as_f32() + 0.5
                && short_first_row.left().as_f32() >= short_pane_bounds.left().as_f32() - 0.5
                && short_first_row.right().as_f32() <= short_pane_bounds.right().as_f32() + 0.5,
            "{short_state}: prefs-tab-image-picgo-url row frame {short_first_row:?} should stay inside pane {short_pane_bounds:?}"
        );
        let short_first_row_label_text = image_row_child_bounds(
            &short_rows_at_top,
            "preference-row:image-picgo-url:label-text",
            short_state,
        );
        assert!(
            short_first_row_label_text.top().as_f32() >= short_pane_bounds.top().as_f32() - 0.5
                && short_first_row_label_text.bottom().as_f32() <= short_pane_bounds.bottom().as_f32() + 0.5
                && short_first_row_label_text.left().as_f32() >= short_pane_bounds.left().as_f32() - 0.5
                && short_first_row_label_text.right().as_f32() <= short_pane_bounds.right().as_f32() + 0.5,
            "{short_state}: preference-row:image-picgo-url:label-text bounds {short_first_row_label_text:?} should stay inside pane {short_pane_bounds:?}"
        );
        let short_first_row_control_inner = image_row_child_bounds(
            &short_rows_at_top,
            "preference-row:image-picgo-url:control-inner",
            short_state,
        );
        assert!(
            short_first_row_control_inner.top().as_f32() >= short_pane_bounds.top().as_f32() - 0.5
                && short_first_row_control_inner.bottom().as_f32() <= short_pane_bounds.bottom().as_f32() + 0.5
                && short_first_row_control_inner.left().as_f32() >= short_pane_bounds.left().as_f32() - 0.5
                && short_first_row_control_inner.right().as_f32() <= short_pane_bounds.right().as_f32() + 0.5,
            "{short_state}: preference-row:image-picgo-url:control-inner bounds {short_first_row_control_inner:?} should stay inside pane {short_pane_bounds:?}"
        );

        let (_, short_max_offset) = short_window
            .read_with(cx, |view, _| {
                let handle = view.page_scroll_handle("preferences-image-scroll");
                (handle.bounds(), handle.max_offset())
            })
            .expect("preferences window should be readable");
        assert!(
            short_max_offset.y > px(0.0),
            "{short_state} should have a positive max_offset for the last content, got {short_max_offset:?} with first row {short_first_row:?} and pane {short_pane_bounds:?}"
        );

        let short_requested_bottom_offset = gpui::point(px(0.0), -short_max_offset.y);
        short_handle.set_offset(short_requested_bottom_offset);
        redraw_preferences(cx, short_window);
        let short_applied_bottom_offset = short_handle.offset();
        assert!(
            (short_applied_bottom_offset.y.as_f32() - short_requested_bottom_offset.y.as_f32()).abs() <= 0.5,
            "{short_state}: requested scroll offset {short_requested_bottom_offset:?} but applied offset {short_applied_bottom_offset:?} after scrolling to the bottom"
        );

        let short_rows_at_bottom = image_row_children(cx, short_window);
        let short_picgo_status_bounds = image_row_child_bounds(
            &short_rows_at_bottom,
            "preference-row:image-picgo-status",
            short_state,
        );
        assert!(
            short_picgo_status_bounds.top().as_f32() >= short_pane_bounds.top().as_f32() - 0.5
                && short_picgo_status_bounds.bottom().as_f32() <= short_pane_bounds.bottom().as_f32() + 0.5
                && short_picgo_status_bounds.left().as_f32() >= short_pane_bounds.left().as_f32() - 0.5
                && short_picgo_status_bounds.right().as_f32() <= short_pane_bounds.right().as_f32() + 0.5,
            "{short_state}: preference-row:image-picgo-status bounds {short_picgo_status_bounds:?} should stay inside pane {short_pane_bounds:?}"
        );
        let short_last_row = short_window
            .read_with(cx, |view, _| {
                view.tab_stops
                    .borrow()
                    .get("prefs-tab-image-reveal-diagram-source")
                    .map(|stop| stop.bounds)
            })
            .expect("preferences window should be readable")
            .unwrap_or_else(|| {
                panic!(
                    "{short_state}: prefs-tab-image-reveal-diagram-source should paint a row frame, got {short_rows_at_bottom:?}"
                )
            });
        assert!(
            short_last_row.top().as_f32() >= short_pane_bounds.top().as_f32() - 0.5
                && short_last_row.bottom().as_f32() <= short_pane_bounds.bottom().as_f32() + 0.5,
            "{short_state}: prefs-tab-image-reveal-diagram-source row frame {short_last_row:?} should stay inside pane {short_pane_bounds:?}"
        );

        let short_requested_zero_offset = gpui::point(px(0.0), px(0.0));
        short_handle.set_offset(short_requested_zero_offset);
        redraw_preferences(cx, short_window);
        let short_applied_zero_offset = short_handle.offset();
        assert!(
            (short_applied_zero_offset.y.as_f32() - short_requested_zero_offset.y.as_f32()).abs() <= 0.5,
            "{short_state}: requested scroll offset {short_requested_zero_offset:?} but applied offset {short_applied_zero_offset:?} after scrolling back to zero"
        );

        let short_rows_at_zero = image_row_children(cx, short_window);
        let short_picgo_row = short_window
            .read_with(cx, |view, _| {
                view.tab_stops
                    .borrow()
                    .get("prefs-tab-image-picgo-url")
                    .map(|stop| stop.bounds)
            })
            .expect("preferences window should be readable")
            .unwrap_or_else(|| {
                panic!(
                    "{short_state}: prefs-tab-image-picgo-url should paint a row frame, got {short_rows_at_zero:?}"
                )
            });
        let short_picgo_label_text = image_row_child_bounds(
            &short_rows_at_zero,
            "preference-row:image-picgo-url:label-text",
            short_state,
        );
        let short_picgo_control_inner = image_row_child_bounds(
            &short_rows_at_zero,
            "preference-row:image-picgo-url:control-inner",
            short_state,
        );
        assert!(
            short_picgo_row.top().as_f32() >= short_pane_bounds.top().as_f32() - 0.5
                && short_picgo_row.bottom().as_f32() <= short_pane_bounds.bottom().as_f32() + 0.5
                && short_picgo_row.left().as_f32() >= short_pane_bounds.left().as_f32() - 0.5
                && short_picgo_row.right().as_f32() <= short_pane_bounds.right().as_f32() + 0.5,
            "{short_state}: prefs-tab-image-picgo-url row frame {short_picgo_row:?} should stay inside pane {short_pane_bounds:?}"
        );
        assert!(
            short_picgo_label_text.top().as_f32() >= short_pane_bounds.top().as_f32() - 0.5
                && short_picgo_label_text.bottom().as_f32() <= short_pane_bounds.bottom().as_f32() + 0.5
                && short_picgo_label_text.left().as_f32() >= short_pane_bounds.left().as_f32() - 0.5
                && short_picgo_label_text.right().as_f32() <= short_pane_bounds.right().as_f32() + 0.5,
            "{short_state}: preference-row:image-picgo-url:label-text bounds {short_picgo_label_text:?} should stay inside pane {short_pane_bounds:?}"
        );
        assert!(
            short_picgo_control_inner.top().as_f32() >= short_pane_bounds.top().as_f32() - 0.5
                && short_picgo_control_inner.bottom().as_f32() <= short_pane_bounds.bottom().as_f32() + 0.5
                && short_picgo_control_inner.left().as_f32() >= short_pane_bounds.left().as_f32() - 0.5
                && short_picgo_control_inner.right().as_f32() <= short_pane_bounds.right().as_f32() + 0.5,
            "{short_state}: preference-row:image-picgo-url:control-inner bounds {short_picgo_control_inner:?} should stay inside pane {short_pane_bounds:?}"
        );
    }

    #[gpui::test]
    async fn preferences_image_row_builtin_width_budget_tracks_dropdown_content(
        cx: &mut TestAppContext,
    ) {
        init_preferences_test_app(cx);
        let theme = cx.update(|cx| cx.global::<ThemeManager>().current().clone());
        let ui_font = cx.update(|cx| FontSettings::ui_font(cx));

        for behavior in IMAGE_PASTE_OPTIONS {
            let window = open_image_page_with_size(
                cx,
                AppPreferences {
                    image_paste_behavior: behavior,
                    ..AppPreferences::default()
                },
                |_| {},
                gpui::size(px(1280.0), px(900.0)),
            );
            let strings = cx.update(|cx| cx.global::<I18nManager>().strings().clone());
            let option_labels = super::PreferencesWindow::image_paste_option_labels(&strings);

            let children = image_row_children(cx, window);
            let find_bounds = |key: &str| -> super::PreferenceRowChildren {
                children
                    .iter()
                    .find(|(candidate, _)| candidate == key)
                    .map(|(_, bounds)| *bounds)
                    .unwrap_or_else(|| {
                        panic!(
                            "{behavior:?}: row key {key} should paint its bounds, got {children:?}"
                        )
                    })
            };
            let row = find_bounds("preference-row:image-paste-behavior");
            let row_frame = window
                .read_with(cx, |view, _| {
                    view.tab_stops
                        .borrow()
                        .get("prefs-tab-image-paste-action")
                        .map(|stop| stop.bounds)
                })
                .expect("preferences window should be readable")
                .unwrap_or_else(|| {
                    panic!(
                        "{behavior:?}: prefs-tab-image-paste-action should paint a tab stop"
                    )
                });
            let mut row_keys = vec![
                "preference-row:image-paste-behavior",
                "preference-row:switch:Reveal image source on click",
                "preference-row:switch:Reveal Markdown source on double-click",
            ];
            let mut tab_keys = vec![
                "prefs-tab-image-paste-action",
                "prefs-tab-image-reveal-on-click",
                "prefs-tab-image-reveal-diagram-source",
            ];
            if behavior == ImagePasteBehavior::UsePicGo {
                row_keys.insert(0, "preference-row:image-picgo-url");
                tab_keys.insert(0, "prefs-tab-image-picgo-url");
            }
            assert_image_row_bounds(cx, &format!("{behavior:?}"), window, &row_keys, &tab_keys);

            let mut widest_trigger: f32 = 0.0;
            let mut longest_label: f32 = 0.0;
            for option_label in option_labels {
                let advance = window
                    .update(cx, |_, window, _| {
                        super::PreferencesWindow::text_advance_width(
                            &option_label,
                            window,
                            &theme,
                            &ui_font,
                        )
                    })
                    .expect("preferences window should be updateable");
                assert!(
                    advance > 0.0,
                    "{behavior:?}: built-in option label {option_label:?} should have positive advance, got {advance:?}"
                );
                longest_label = longest_label.max(advance);
                widest_trigger = widest_trigger.max(
                    advance
                        + 2.0 * IMAGE_TRIGGER_PADDING_X
                        + IMAGE_TRIGGER_GAP
                        + IMAGE_TRIGGER_CARET_WIDTH
                        + 2.0 * theme.dimensions.dialog_border_width,
                );
            }
            assert!(
                longest_label > 0.0,
                "{behavior:?}: longest built-in option label advance should be positive, got {longest_label:?}"
            );
            assert!(
                widest_trigger > 0.0,
                "{behavior:?}: widest built-in trigger width should be positive, got {widest_trigger:?}"
            );
            let wide_enough_for_full_trigger =
                row_frame.size.width + px(0.5) >= px(longest_label + IMAGE_ROW_GAP + widest_trigger);
            if wide_enough_for_full_trigger {
                assert!(
                    widest_trigger <= IMAGE_CONTROL_MAX_WIDTH + 0.5,
                    "{behavior:?}: widest built-in trigger width {widest_trigger:?} should fit within IMAGE_CONTROL_MAX_WIDTH {max_width:?} at a wide window",
                    max_width = IMAGE_CONTROL_MAX_WIDTH
                );
            }

            let selected_label =
                super::PreferencesWindow::image_paste_behavior_label(behavior, &strings);
            let selected_advance = window
                .update(cx, |_, window, _| {
                    super::PreferencesWindow::text_advance_width(
                        &selected_label,
                        window,
                        &theme,
                        &ui_font,
                    )
                })
                .expect("preferences window should be updateable");
            assert!(
                selected_advance > 0.0,
                "{behavior:?}: selected built-in option label {selected_label:?} should have positive advance, got {selected_advance:?}"
            );
            assert!(
                row.control.size.width + px(0.5)
                    >= px(widest_trigger.min(IMAGE_CONTROL_MAX_WIDTH)),
                "{behavior:?}: image paste control wrapper width {control:?} should be budgeted for the widest built-in trigger {widest_trigger:?} within IMAGE_CONTROL_MAX_WIDTH {max_width:?}",
                control = row.control,
                max_width = IMAGE_CONTROL_MAX_WIDTH
            );
            if wide_enough_for_full_trigger {
                assert!(
                    row.label.size.width + px(0.5) >= px(longest_label),
                    "{behavior:?}: image paste label wrapper width {label:?} should be at least the longest built-in label advance {longest_label:?}",
                    label = row.label
                );
            }
        }
    }

    #[gpui::test]
    async fn preferences_image_row_switch_label_budget_against_the_switch(
        cx: &mut TestAppContext,
    ) {
        init_preferences_test_app(cx);
        let theme = cx.update(|cx| cx.global::<ThemeManager>().current().clone());
        let ui_font = cx.update(|cx| FontSettings::ui_font(cx));

        let baseline_window = open_image_page_with_size(
            cx,
            AppPreferences {
                image_paste_behavior: ImagePasteBehavior::CopyToNamedAssetsFolder,
                ..AppPreferences::default()
            },
            |_| {},
            gpui::size(px(2000.0), px(900.0)),
        );
        redraw_preferences(cx, baseline_window);

        let baseline_strings = cx.update(|cx| cx.global::<I18nManager>().strings().clone());
        let baseline_children = image_row_children(cx, baseline_window);
        let _baseline_paste_row = baseline_children
            .iter()
            .find(|(key, _)| key == "preference-row:image-paste-behavior")
            .map(|(_, bounds)| *bounds)
            .unwrap_or_else(|| {
                panic!(
                    "image-switch-label-budget: row key preference-row:image-paste-behavior should paint its bounds, got {baseline_children:?}"
                )
            });
        let baseline_paste_tab_frame = baseline_window
            .read_with(cx, |view, _| {
                view.tab_stops
                    .borrow()
                    .get("prefs-tab-image-paste-action")
                    .map(|stop| stop.bounds)
            })
            .expect("preferences window should be readable")
            .unwrap_or_else(|| {
                panic!(
                    "image-switch-label-budget: prefs-tab-image-paste-action should paint a row frame, got {baseline_children:?}"
                )
            });
        let baseline_paste_control = baseline_children
            .iter()
            .find(|(key, _)| key == "preference-row:image-paste-behavior")
            .map(|(_, bounds)| *bounds)
            .expect("image-switch-label-budget: paste row should have been recorded");
        let baseline_paste_control_width = baseline_paste_control.control.size.width.as_f32();
        let baseline_row_width = baseline_paste_tab_frame.size.width.as_f32();
        let baseline_option_labels = super::PreferencesWindow::image_paste_option_labels(&baseline_strings);
        let mut baseline_max_option_advance = 0.0_f32;
        for option_label in baseline_option_labels {
            let advance = baseline_window
                .update(cx, |_, window, _| {
                    super::PreferencesWindow::text_advance_width(
                        &option_label,
                        window,
                        &theme,
                        &ui_font,
                    )
                })
                .expect("preferences window should be updateable");
            baseline_max_option_advance = baseline_max_option_advance.max(advance);
        }
        let baseline_dropdown_budget = baseline_row_width - IMAGE_ROW_GAP - baseline_paste_control_width;
        assert!(
            baseline_max_option_advance > 0.0,
            "image-switch-label-budget: built-in option labels should measure to a positive width, got {baseline_max_option_advance:?}"
        );
        let baseline_switch_budget = baseline_row_width - IMAGE_ROW_GAP - IMAGE_SWITCH_WIDTH;
        assert!(
            baseline_switch_budget > baseline_dropdown_budget + 0.5,
            "image-switch-label-budget: switch budget {baseline_switch_budget:.2}px should exceed dropdown budget {baseline_dropdown_budget:.2}px by at least half a pixel at this viewport"
        );

        let base_switch_label = baseline_strings.preferences_reveal_image_source_on_click.clone();
        let mut chosen_label = None;
        let mut chosen_advance = 0.0_f32;
        for repeat in 1..=12 {
            let candidate = format!("{base_switch_label}{}", " with a localized suffix".repeat(repeat));
            let advance = baseline_window
                .update(cx, |_, window, _| {
                    super::PreferencesWindow::text_advance_width(
                        &candidate,
                        window,
                        &theme,
                        &ui_font,
                    )
                })
                .expect("preferences window should be updateable");
            if advance > baseline_dropdown_budget && advance <= baseline_switch_budget {
                chosen_advance = advance;
                chosen_label = Some(candidate);
                break;
            }
        }
        let chosen_label = chosen_label.unwrap_or_else(|| {
            panic!(
                "image-switch-label-budget: could not find a switch label between the dropdown budget {baseline_dropdown_budget:.2}px and the switch budget {baseline_switch_budget:.2}px"
            )
        });
        assert!(
            chosen_advance > baseline_dropdown_budget,
            "image-switch-label-budget: chosen switch label {chosen_label:?} should exceed the dropdown budget {baseline_dropdown_budget:.2}px, got advance {chosen_advance:.2}px"
        );
        assert!(
            chosen_advance <= baseline_switch_budget + 0.5,
            "image-switch-label-budget: chosen switch label {chosen_label:?} should fit within the switch budget {baseline_switch_budget:.2}px, got advance {chosen_advance:.2}px"
        );

        let window = open_image_page_with_size(
            cx,
            AppPreferences {
                image_paste_behavior: ImagePasteBehavior::CopyToNamedAssetsFolder,
                ..AppPreferences::default()
            },
            |manager| {
                let chosen_label = chosen_label.clone();
                manager.rewrite_strings_for_test(|strings| {
                    strings.preferences_reveal_image_source_on_click = chosen_label;
                });
            },
            gpui::size(px(2000.0), px(900.0)),
        );
        redraw_preferences(cx, window);

        let strings = cx.update(|cx| cx.global::<I18nManager>().strings().clone());
        let state = "image-switch-label-budget";
        let switch_row_key = format!(
            "preference-row:switch:{}",
            strings.preferences_reveal_image_source_on_click
        );
        let _switch_label_key = format!("{switch_row_key}:label");
        let switch_label_text_key = format!("{switch_row_key}:label-text");
        let switch_control_inner_key = format!("{switch_row_key}:control-inner");
        let paste_row_key = "preference-row:image-paste-behavior";
        let paste_label_key = "preference-row:image-paste-behavior:label-text";
        let paste_control_inner_key = "preference-row:image-paste-behavior:control-inner";

        let rows = image_row_children(cx, window);
        let find_row = |key: &str| -> super::PreferenceRowChildren {
            rows.iter()
                .find(|(candidate, _)| candidate == key)
                .map(|(_, bounds)| *bounds)
                .unwrap_or_else(|| {
                    panic!("{state}: row key {key} should paint its bounds, got {rows:?}")
                })
        };
        let switch_row = find_row(&switch_row_key);
        let paste_row = find_row(paste_row_key);
        let switch_label_text = image_row_child_bounds(&rows, &switch_label_text_key, state);
        let switch_control_inner = image_row_child_bounds(&rows, &switch_control_inner_key, state);
        let paste_label_text = image_row_child_bounds(&rows, paste_label_key, state);
        let paste_control_inner = image_row_child_bounds(&rows, paste_control_inner_key, state);
        let viewport = window
            .read_with(cx, |view, _| view.page_scroll_handle("preferences-image-scroll").bounds())
            .expect("preferences window should be readable");
        let within_0_5 = |actual: Pixels, expected: Pixels| {
            actual >= expected - px(0.5) && actual <= expected + px(0.5)
        };
        let switch_row_frame = window
            .read_with(cx, |view, _| {
                view.tab_stops
                    .borrow()
                    .get("prefs-tab-image-reveal-on-click")
                    .map(|stop| stop.bounds)
            })
            .expect("preferences window should be readable")
            .unwrap_or_else(|| {
                panic!(
                    "{state}: prefs-tab-image-reveal-on-click should paint a row frame, got {rows:?}"
                )
            });
        let paste_row_frame = window
            .read_with(cx, |view, _| {
                view.tab_stops
                    .borrow()
                    .get("prefs-tab-image-paste-action")
                    .map(|stop| stop.bounds)
            })
            .expect("preferences window should be readable")
            .unwrap_or_else(|| {
                panic!(
                    "{state}: prefs-tab-image-paste-action should paint a row frame, got {rows:?}"
                )
            });

        assert!(
            switch_row.label.size.width >= px(chosen_advance) - px(0.5),
            "{state}: {switch_row_key}: label wrapper width {label_width:?} should accommodate the measured advance {chosen_advance:.2}px, got label wrapper {label:?}",
            label_width = switch_row.label.size.width,
            label = switch_row.label,
        );
        assert!(
            switch_label_text.left() >= switch_row.label.left() - px(0.5)
                && switch_label_text.right() <= switch_row.label.right() + px(0.5)
                && switch_label_text.top() >= switch_row.label.top() - px(0.5)
                && switch_label_text.bottom() <= switch_row.label.bottom() + px(0.5),
            "{state}: {switch_row_key}: label-text {switch_label_text:?} should paint inside label wrapper {label:?} for measured advance {chosen_advance:.2}px",
            label = switch_row.label,
        );
        assert!(
            within_0_5(switch_control_inner.right(), paste_control_inner.right()),
            "{state}: {switch_row_key}: control-inner right edge {switch_control_inner:?} should match {paste_row_key}:control-inner {paste_control_inner:?}"
        );
        assert!(
            within_0_5(switch_row.label.left(), paste_row.label.left()),
            "{state}: {switch_row_key}: label wrapper left edge {switch_left:?} should match {paste_row_key}: label wrapper left edge {paste_left:?}",
            switch_left = switch_row.label.left(),
            paste_left = paste_row.label.left(),
        );
        assert!(
            switch_row.control.left() >= switch_row.label.right() + px(IMAGE_ROW_GAP) - px(0.5),
            "{state}: {switch_row_key}: control wrapper {control:?} should start at least {gap}px after label wrapper {label:?}",
            control = switch_row.control,
            label = switch_row.label,
            gap = IMAGE_ROW_GAP,
        );
        assert!(
            paste_row.control.left() >= paste_row.label.right() + px(IMAGE_ROW_GAP) - px(0.5),
            "{state}: {paste_row_key}: control wrapper {control:?} should start at least {gap}px after label wrapper {label:?}",
            control = paste_row.control,
            label = paste_row.label,
            gap = IMAGE_ROW_GAP,
        );
        for (row_name, bounds) in [
            ("switch row frame", switch_row_frame),
            ("switch label wrapper", switch_row.label),
            ("switch control wrapper", switch_row.control),
            ("switch label-text", switch_label_text),
            ("switch control-inner", switch_control_inner),
            ("paste row frame", paste_row_frame),
            ("paste label wrapper", paste_row.label),
            ("paste control wrapper", paste_row.control),
            ("paste label-text", paste_label_text),
            ("paste control-inner", paste_control_inner),
        ] {
            assert!(
                bounds.left() >= viewport.left() - px(0.5)
                    && bounds.right() <= viewport.right() + px(0.5)
                    && bounds.top() >= viewport.top() - px(0.5)
                    && bounds.bottom() <= viewport.bottom() + px(0.5),
                "{state}: {switch_row_key}: {row_name} bounds {bounds:?} should stay inside the preferences-image-scroll viewport {viewport:?}"
            );
        }
        assert!(
            chosen_advance > baseline_dropdown_budget,
            "{state}: {switch_row_key}: measured advance {chosen_advance:.2}px should exceed the dropdown-width budget {baseline_dropdown_budget:.2}px so the label would have been truncated if the switch were budgeted against the dropdown column"
        );
    }

    #[gpui::test]
    async fn preferences_image_row_capped_trigger_floor_keeps_fitting_label(
        cx: &mut TestAppContext,
    ) {
        init_preferences_test_app(cx);
        let state = "image-control-floor-truncates-fitting-label";
        let theme = cx.update(|cx| cx.global::<ThemeManager>().current().clone());
        let ui_font = cx.update(|cx| FontSettings::ui_font(cx));
        let dialog_border_width = theme.dimensions.dialog_border_width;
        let paste_row_key = "preference-row:image-paste-behavior";
        let paste_row_frame_key = "prefs-tab-image-paste-action";

        let baseline_window = open_image_page_with_size(
            cx,
            AppPreferences {
                image_paste_behavior: ImagePasteBehavior::CopyToNamedAssetsFolder,
                ..AppPreferences::default()
            },
            |manager| {
                manager.rewrite_strings_for_test(|strings| {
                    strings.preferences_image_paste_behavior =
                        "Baseline image paste behavior label used only to measure the capped row width"
                            .into();
                    strings.preferences_image_paste_none = "None".into();
                    strings.preferences_image_paste_copy_to_document_folder = "Copy".into();
                    strings.preferences_image_paste_copy_to_assets_folder = "Assets".into();
                    strings.preferences_image_paste_copy_to_named_assets_folder = "Named".into();
                    strings.preferences_image_paste_picgo = "Go".into();
                });
            },
            gpui::size(px(720.0), px(480.0)),
        );
        redraw_preferences(cx, baseline_window);

        let baseline_strings = cx.update(|cx| cx.global::<I18nManager>().strings().clone());
        let baseline_rows = image_row_children(cx, baseline_window);
        let baseline_row_frame = baseline_window
            .read_with(cx, |view, _| {
                view.tab_stops
                    .borrow()
                    .get(paste_row_frame_key)
                    .map(|stop| stop.bounds)
            })
            .expect("preferences window should be readable")
            .unwrap_or_else(|| {
                panic!(
                    "{state}: {paste_row_frame_key} should paint a row frame, got {baseline_rows:?}"
                )
            });
        let baseline_row_width = baseline_row_frame.size.width.as_f32();
        let short_option_labels = super::PreferencesWindow::image_paste_option_labels(&baseline_strings);
        let mut widest_trigger = 0.0_f32;
        for option_label in &short_option_labels {
            let advance = baseline_window
                .update(cx, |_, window, _| {
                    super::PreferencesWindow::text_advance_width(option_label, window, &theme, &ui_font)
                })
                .expect("preferences window should be updateable");
            let trigger_width = advance
                + 2.0 * IMAGE_TRIGGER_PADDING_X
                + IMAGE_TRIGGER_GAP
                + IMAGE_TRIGGER_CARET_WIDTH
                + 2.0 * dialog_border_width;
            widest_trigger = widest_trigger.max(trigger_width);
        }
        assert!(
            widest_trigger <= IMAGE_CONTROL_MIN_WIDTH,
            "{state}: widest trigger width {widest_trigger:.2}px from short option labels {short_option_labels:?} should stay at or below IMAGE_CONTROL_MIN_WIDTH {IMAGE_CONTROL_MIN_WIDTH:.2}px"
        );

        let mut chosen_label = None;
        let mut chosen_advance = 0.0_f32;
        for repeat in 0..=120 {
            let candidate = format!("Save to named assets folder{}", "x".repeat(repeat));
            let advance = baseline_window
                .update(cx, |_, window, _| {
                    super::PreferencesWindow::text_advance_width(&candidate, window, &theme, &ui_font)
                })
                .expect("preferences window should be updateable");
            if advance + IMAGE_ROW_GAP + widest_trigger <= baseline_row_width
                && advance + IMAGE_ROW_GAP + IMAGE_CONTROL_MIN_WIDTH > baseline_row_width
            {
                chosen_advance = advance;
                chosen_label = Some(candidate);
                break;
            }
        }
        let chosen_label = chosen_label.unwrap_or_else(|| {
            panic!(
                "{state}: could not find a long paste-behavior label that fits between widest trigger {widest_trigger:.2}px and min control width {IMAGE_CONTROL_MIN_WIDTH:.2}px for row width {baseline_row_width:.2}px"
            )
        });
        assert!(
            chosen_advance > IMAGE_ROW_GAP + 0.0,
            "{state}: chosen label {chosen_label:?} should have a positive advance, got {chosen_advance:.2}px"
        );
        assert!(
            chosen_advance + IMAGE_ROW_GAP + widest_trigger <= baseline_row_width,
            "{state}: chosen label {chosen_label:?} with advance {chosen_advance:.2}px should fit beside the widest short trigger {widest_trigger:.2}px inside the baseline row width {baseline_row_width:.2}px"
        );
        assert!(
            chosen_advance + IMAGE_ROW_GAP + IMAGE_CONTROL_MIN_WIDTH > baseline_row_width,
            "{state}: chosen label {chosen_label:?} with advance {chosen_advance:.2}px should force the dropdown control below IMAGE_CONTROL_MIN_WIDTH {IMAGE_CONTROL_MIN_WIDTH:.2}px inside the baseline row width {baseline_row_width:.2}px"
        );

        let window = open_image_page_with_size(
            cx,
            AppPreferences {
                image_paste_behavior: ImagePasteBehavior::CopyToNamedAssetsFolder,
                ..AppPreferences::default()
            },
            {
                let chosen_label = chosen_label.clone();
                move |manager| {
                    manager.rewrite_strings_for_test(|strings| {
                        strings.preferences_image_paste_behavior = chosen_label.clone();
                        strings.preferences_image_paste_none = "None".into();
                        strings.preferences_image_paste_copy_to_document_folder = "Copy".into();
                        strings.preferences_image_paste_copy_to_assets_folder = "Assets".into();
                        strings.preferences_image_paste_copy_to_named_assets_folder = "Named".into();
                        strings.preferences_image_paste_picgo = "Go".into();
                    });
                }
            },
            gpui::size(px(720.0), px(480.0)),
        );
        redraw_preferences(cx, window);

        let strings = cx.update(|cx| cx.global::<I18nManager>().strings().clone());
        let rows = image_row_children(cx, window);
        let find_row = |key: &str| -> super::PreferenceRowChildren {
            rows.iter()
                .find(|(candidate, _)| candidate == key)
                .map(|(_, bounds)| *bounds)
                .unwrap_or_else(|| {
                    panic!(
                        "{state}: row key {key} should paint its bounds, got {rows:?}"
                    )
                })
        };
        let paste_row_frame = window
            .read_with(cx, |view, _| {
                view.tab_stops
                    .borrow()
                    .get(paste_row_frame_key)
                    .map(|stop| stop.bounds)
            })
            .expect("preferences window should be readable")
            .unwrap_or_else(|| {
                panic!(
                    "{state}: {paste_row_frame_key} should paint a row frame, got {rows:?}"
                )
            });
        let row_width = paste_row_frame.size.width.as_f32();
        let paste_row = find_row(paste_row_key);
        let paste_label_text_key = format!("{paste_row_key}:label-text");
        let paste_control_inner_key = format!("{paste_row_key}:control-inner");
        let paste_label = paste_row.label;
        let paste_label_text = image_row_child_bounds(&rows, &paste_label_text_key, state);
        let paste_control_inner = image_row_child_bounds(&rows, &paste_control_inner_key, state);
        let selected_option_label = super::PreferencesWindow::image_paste_behavior_label(
            ImagePasteBehavior::CopyToNamedAssetsFolder,
            &strings,
        );
        let selected_option_labels = super::PreferencesWindow::image_paste_option_labels(&strings);
        assert!(
            selected_option_labels
                .iter()
                .any(|label| label == &selected_option_label),
            "{state}: selected dropdown label {selected_option_label:?} should be one of the image paste option labels {selected_option_labels:?}"
        );
        let selected_option_advance = window
            .update(cx, |_, window, _| {
                super::PreferencesWindow::text_advance_width(
                    &selected_option_label,
                    window,
                    &theme,
                    &ui_font,
                )
            })
            .expect("preferences window should be updateable");
        let selected_trigger_width = selected_option_advance
            + 2.0 * IMAGE_TRIGGER_PADDING_X
            + IMAGE_TRIGGER_GAP
            + IMAGE_TRIGGER_CARET_WIDTH
            + 2.0 * dialog_border_width;
        let paste_label_advance = window
            .update(cx, |_, window, _| {
                super::PreferencesWindow::text_advance_width(
                    &strings.preferences_image_paste_behavior,
                    window,
                    &theme,
                    &ui_font,
                )
            })
            .expect("preferences window should be updateable");
        assert!(
            paste_row.label.size.width >= px(paste_label_advance) - px(0.5),
            "{state}: {paste_row_key}:label width {label:?} should accommodate the measured label advance {paste_label_advance:.2}px",
            label = paste_row.label,
        );
        assert!(
            paste_label_text.left() >= paste_row.label.left() - px(0.5)
                && paste_label_text.right() <= paste_row.label.right() + px(0.5)
                && paste_label_text.top() >= paste_row.label.top() - px(0.5)
                && paste_label_text.bottom() <= paste_row.label.bottom() + px(0.5),
            "{state}: {paste_row_key}:label-text bounds {paste_label_text:?} should paint inside label wrapper {label:?}",
            label = paste_row.label,
        );
        assert!(
            paste_control_inner.left() >= paste_row.control.left() - px(0.5)
                && paste_control_inner.right() <= paste_row.control.right() + px(0.5)
                && paste_control_inner.top() >= paste_row.control.top() - px(0.5)
                && paste_control_inner.bottom() <= paste_row.control.bottom() + px(0.5),
            "{state}: {paste_row_key}:control-inner bounds {paste_control_inner:?} should paint inside control wrapper {control:?}",
            control = paste_row.control,
        );
        assert!(
            paste_row.control.size.width + px(0.5) >= px(widest_trigger),
            "{state}: {paste_row_key}:control width {control:?} should cover the measured trigger width {widest_trigger:.2}px",
            control = paste_row.control.size.width,
        );
        assert!(
            paste_row.control.size.width <= px(row_width - paste_label_advance - IMAGE_ROW_GAP) + px(0.5),
            "{state}: {paste_row_key}:control width {control:?} should not exceed the available width from row width {row_width:.2}px and label advance {paste_label_advance:.2}px",
            control = paste_row.control.size.width,
        );
        assert!(
            paste_row.control.size.width < px(IMAGE_CONTROL_MIN_WIDTH),
            "{state}: {paste_row_key}:control width {control:?} should stay below IMAGE_CONTROL_MIN_WIDTH {IMAGE_CONTROL_MIN_WIDTH:.2}px",
            control = paste_row.control.size.width,
        );
        assert!(
            paste_row.control.left() >= paste_row.label.right() + px(IMAGE_ROW_GAP) - px(0.5),
            "{state}: {paste_row_key}:control {control:?} should start at least {gap}px after label {label:?}",
            control = paste_row.control,
            label = paste_row.label,
            gap = IMAGE_ROW_GAP,
        );

        let viewport = window
            .read_with(cx, |view, _| {
                view.page_scroll_handle("preferences-image-scroll").bounds()
            })
            .expect("preferences window should be readable");
        let switch_row_keys = [
            format!("preference-row:switch:{}", strings.preferences_reveal_image_source_on_click),
            format!(
                "preference-row:switch:{}",
                strings.preferences_reveal_diagram_source_on_double_click
            ),
        ];
        let switch_row_frames = ["prefs-tab-image-reveal-on-click", "prefs-tab-image-reveal-diagram-source"]
            .into_iter()
            .map(|frame_key| {
                window
                    .read_with(cx, |view, _| {
                        view.tab_stops
                            .borrow()
                            .get(frame_key)
                            .map(|stop| stop.bounds)
                    })
                    .expect("preferences window should be readable")
                    .unwrap_or_else(|| {
                        panic!("{state}: {frame_key} should paint a row frame, got {rows:?}")
                    })
            })
            .collect::<Vec<_>>();
        for (row_key, bounds) in [
            (paste_row_key, paste_row_frame),
            (switch_row_keys[0].as_str(), switch_row_frames[0]),
            (switch_row_keys[1].as_str(), switch_row_frames[1]),
        ] {
            assert!(
                bounds.left() >= viewport.left() - px(0.5)
                    && bounds.right() <= viewport.right() + px(0.5)
                    && bounds.top() >= viewport.top() - px(0.5)
                    && bounds.bottom() <= viewport.bottom() + px(0.5),
                "{state}: {row_key} frame {bounds:?} should stay inside the preferences-image-scroll viewport {viewport:?}"
            );
        }
        for (row_key, bounds) in [
            (paste_row_key, paste_row.label),
            (paste_row_key, paste_row.control),
            (paste_row_key, paste_label_text),
            (paste_row_key, paste_control_inner),
        ] {
            assert!(
                bounds.left() >= viewport.left() - px(0.5)
                    && bounds.right() <= viewport.right() + px(0.5)
                    && bounds.top() >= viewport.top() - px(0.5)
                    && bounds.bottom() <= viewport.bottom() + px(0.5),
                "{state}: {row_key} bounds {bounds:?} should stay inside the preferences-image-scroll viewport {viewport:?}"
            );
        }
        for (row_key, label_key, control_key) in [
            (
                switch_row_keys[0].clone(),
                format!("{}:label-text", switch_row_keys[0]),
                format!("{}:control-inner", switch_row_keys[0]),
            ),
            (
                switch_row_keys[1].clone(),
                format!("{}:label-text", switch_row_keys[1]),
                format!("{}:control-inner", switch_row_keys[1]),
            ),
        ] {
            let row = find_row(&row_key);
            let label_text = image_row_child_bounds(&rows, &label_key, state);
            let control_inner = image_row_child_bounds(&rows, &control_key, state);
            assert!(
                row.label.left().as_f32() >= paste_row.label.left().as_f32() - 0.5
                    && row.label.left().as_f32() <= paste_row.label.left().as_f32() + 0.5,
                "{state}: {row_key}:label left edge {switch_left:?} should match {paste_row_key}:label left edge {paste_left:?}",
                switch_left = row.label.left(),
                paste_left = paste_row.label.left(),
            );
            assert!(
                control_inner.right().as_f32() >= paste_control_inner.right().as_f32() - 0.5
                    && control_inner.right().as_f32() <= paste_control_inner.right().as_f32() + 0.5,
                "{state}: {row_key}:control-inner right edge {switch_right:?} should match {paste_row_key}:control-inner right edge {paste_right:?}",
                switch_right = control_inner.right(),
                paste_right = paste_control_inner.right(),
            );
            assert!(
                row.label.left() >= viewport.left() - px(0.5)
                    && row.label.right() <= viewport.right() + px(0.5)
                    && row.label.top() >= viewport.top() - px(0.5)
                    && row.label.bottom() <= viewport.bottom() + px(0.5),
                "{state}: {row_key}:label bounds {label:?} should stay inside the preferences-image-scroll viewport {viewport:?}",
                label = row.label,
            );
            assert!(
                row.control.left() >= viewport.left() - px(0.5)
                    && row.control.right() <= viewport.right() + px(0.5)
                    && row.control.top() >= viewport.top() - px(0.5)
                    && row.control.bottom() <= viewport.bottom() + px(0.5),
                "{state}: {row_key}:control bounds {control:?} should stay inside the preferences-image-scroll viewport {viewport:?}",
                control = row.control,
            );
            assert!(
                label_text.left() >= viewport.left() - px(0.5)
                    && label_text.right() <= viewport.right() + px(0.5)
                    && label_text.top() >= viewport.top() - px(0.5)
                    && label_text.bottom() <= viewport.bottom() + px(0.5),
                "{state}: {row_key}:label-text bounds {label_text:?} should stay inside the preferences-image-scroll viewport {viewport:?}"
            );
            assert!(
                control_inner.left() >= viewport.left() - px(0.5)
                    && control_inner.right() <= viewport.right() + px(0.5)
                    && control_inner.top() >= viewport.top() - px(0.5)
                    && control_inner.bottom() <= viewport.bottom() + px(0.5),
                "{state}: {row_key}:control-inner bounds {control_inner:?} should stay inside the preferences-image-scroll viewport {viewport:?}"
            );
        }
    }

    #[gpui::test]
    async fn preferences_image_row_long_picgo_label_keeps_paste_label(
        cx: &mut TestAppContext,
    ) {
        init_preferences_test_app(cx);
        let state = "image-row-long-picgo-label-keeps-paste-label";
        let theme = cx.update(|cx| cx.global::<ThemeManager>().current().clone());
        let ui_font = cx.update(|cx| FontSettings::ui_font(cx));
        let dialog_border_width = theme.dimensions.dialog_border_width;
        let paste_row_key = "preference-row:image-paste-behavior";
        let paste_row_frame_key = "prefs-tab-image-paste-action";

        let baseline_window = open_image_page_with_size(
            cx,
            AppPreferences {
                image_paste_behavior: ImagePasteBehavior::CopyToNamedAssetsFolder,
                ..AppPreferences::default()
            },
            |manager| {
                manager.rewrite_strings_for_test(|strings| {
                    strings.preferences_image_paste_behavior = "Paste".into();
                    strings.preferences_image_paste_none = "None".into();
                    strings.preferences_image_paste_copy_to_document_folder = "Copy".into();
                    strings.preferences_image_paste_copy_to_assets_folder = "Assets".into();
                    strings.preferences_image_paste_copy_to_named_assets_folder = "Named".into();
                    strings.preferences_image_paste_picgo = "Go".into();
                });
            },
            gpui::size(px(720.0), px(480.0)),
        );
        redraw_preferences(cx, baseline_window);

        let baseline_strings = cx.update(|cx| cx.global::<I18nManager>().strings().clone());
        let baseline_rows = image_row_children(cx, baseline_window);
        let baseline_row_frame = baseline_window
            .read_with(cx, |view, _| {
                view.tab_stops
                    .borrow()
                    .get(paste_row_frame_key)
                    .map(|stop| stop.bounds)
            })
            .expect("preferences window should be readable")
            .unwrap_or_else(|| {
                panic!(
                    "{state}: {paste_row_frame_key} should paint a row frame, got {baseline_rows:?}"
                )
            });
        let baseline_row_width = baseline_row_frame.size.width.as_f32();
        let short_option_labels = super::PreferencesWindow::image_paste_option_labels(&baseline_strings);
        let mut widest_trigger = 0.0_f32;
        for option_label in &short_option_labels {
            let advance = baseline_window
                .update(cx, |_, window, _| {
                    super::PreferencesWindow::text_advance_width(option_label, window, &theme, &ui_font)
                })
                .expect("preferences window should be updateable");
            let trigger_width = advance
                + 2.0 * IMAGE_TRIGGER_PADDING_X
                + IMAGE_TRIGGER_GAP
                + IMAGE_TRIGGER_CARET_WIDTH
                + 2.0 * dialog_border_width;
            widest_trigger = widest_trigger.max(trigger_width);
        }
        assert!(
            widest_trigger <= IMAGE_CONTROL_MIN_WIDTH,
            "{state}: widest trigger width {widest_trigger:.2}px from short option labels {short_option_labels:?} should stay at or below IMAGE_CONTROL_MIN_WIDTH {IMAGE_CONTROL_MIN_WIDTH:.2}px"
        );

        let mut picgo_label = None;
        let mut picgo_advance = 0.0_f32;
        for repeat in 0..=400 {
            let candidate = format!("PicGo server URL{}", "x".repeat(repeat));
            let advance = baseline_window
                .update(cx, |_, window, _| {
                    super::PreferencesWindow::text_advance_width(&candidate, window, &theme, &ui_font)
                })
                .expect("preferences window should be updateable");
            if advance > baseline_row_width {
                picgo_advance = advance;
                picgo_label = Some(candidate);
                break;
            }
        }
        let picgo_label = picgo_label.unwrap_or_else(|| {
            panic!(
                "{state}: could not find a PicGo label that exceeds the baseline row width {baseline_row_width:.2}px"
            )
        });

        let mut paste_label = None;
        let mut window = None;
        let mut paste_advance = 0.0_f32;
        let mut paste_row_width = 0.0_f32;
        for repeat in 0..=120 {
            let candidate = format!("Paste{}", "x".repeat(repeat));
            let advance = baseline_window
                .update(cx, |_, window, _| {
                    super::PreferencesWindow::text_advance_width(&candidate, window, &theme, &ui_font)
                })
                .expect("preferences window should be updateable");
            let search_window = open_image_page_with_size(
                cx,
                AppPreferences {
                    image_paste_behavior: ImagePasteBehavior::CopyToNamedAssetsFolder,
                    ..AppPreferences::default()
                },
                {
                    let candidate = candidate.clone();
                    let picgo_label = picgo_label.clone();
                    move |manager| {
                        manager.rewrite_strings_for_test(|strings| {
                            strings.preferences_image_paste_behavior = candidate.clone();
                            strings.preferences_picgo_server_url = picgo_label.clone();
                            strings.preferences_image_paste_none = "None".into();
                            strings.preferences_image_paste_copy_to_document_folder = "Copy".into();
                            strings.preferences_image_paste_copy_to_assets_folder = "Assets".into();
                            strings.preferences_image_paste_copy_to_named_assets_folder = "Named".into();
                            strings.preferences_image_paste_picgo = "Go".into();
                        });
                    }
                },
                gpui::size(px(720.0), px(480.0)),
            );
            redraw_preferences(cx, search_window);
            let search_row_frame = search_window
                .read_with(cx, |view, _| {
                    view.tab_stops
                        .borrow()
                        .get(paste_row_frame_key)
                        .map(|stop| stop.bounds)
                })
                .expect("preferences window should be readable")
                .unwrap_or_else(|| {
                    panic!(
                        "{state}: {paste_row_frame_key} should paint a row frame for candidate {candidate:?}"
                    )
                });
            let search_row_width = search_row_frame.size.width.as_f32();
            if advance > 0.0
                && advance + IMAGE_ROW_GAP + widest_trigger <= search_row_width
                && advance + IMAGE_ROW_GAP + IMAGE_CONTROL_MIN_WIDTH > search_row_width
            {
                paste_advance = advance;
                paste_row_width = search_row_width;
                paste_label = Some(candidate);
                window = Some(search_window);
                break;
            }
        }
        let paste_label = paste_label.unwrap_or_else(|| {
            panic!(
                "{state}: could not find a paste-behavior label that fits beside widest trigger {widest_trigger:.2}px but not beside IMAGE_CONTROL_MIN_WIDTH {IMAGE_CONTROL_MIN_WIDTH:.2}px within row width {baseline_row_width:.2}px"
            )
        });

        assert!(
            paste_advance > 0.0,
            "{state}: paste label {paste_label:?} should measure to a positive width, got {paste_advance:.2}px"
        );
        assert!(
            picgo_advance > 0.0,
            "{state}: PicGo label {picgo_label:?} should measure to a positive width, got {picgo_advance:.2}px"
        );
        assert!(
            widest_trigger <= IMAGE_CONTROL_MIN_WIDTH,
            "{state}: widest trigger width {widest_trigger:.2}px should stay at or below IMAGE_CONTROL_MIN_WIDTH {IMAGE_CONTROL_MIN_WIDTH:.2}px"
        );
        assert!(
            paste_advance + IMAGE_ROW_GAP + widest_trigger <= paste_row_width,
            "{state}: paste label {paste_label:?} with advance {paste_advance:.2}px should fit beside the measured widest trigger {widest_trigger:.2}px within row width {paste_row_width:.2}px"
        );
        assert!(
            paste_advance + IMAGE_ROW_GAP + IMAGE_CONTROL_MIN_WIDTH > paste_row_width,
            "{state}: paste label {paste_label:?} with advance {paste_advance:.2}px should not fit beside IMAGE_CONTROL_MIN_WIDTH {IMAGE_CONTROL_MIN_WIDTH:.2}px within row width {paste_row_width:.2}px"
        );
        assert!(
            picgo_advance > paste_advance,
            "{state}: PicGo label {picgo_label:?} with advance {picgo_advance:.2}px should exceed paste label {paste_label:?} with advance {paste_advance:.2}px"
        );
        assert!(
            picgo_advance + IMAGE_ROW_GAP + widest_trigger > paste_row_width,
            "{state}: PicGo label {picgo_label:?} with advance {picgo_advance:.2}px should overflow row width {paste_row_width:.2}px when paired with the widest trigger {widest_trigger:.2}px"
        );

        let window = window.unwrap_or_else(|| {
            panic!(
                "{state}: could not find a paste-behavior label that fits beside widest trigger {widest_trigger:.2}px but not beside IMAGE_CONTROL_MIN_WIDTH {IMAGE_CONTROL_MIN_WIDTH:.2}px within row width {baseline_row_width:.2}px"
            )
        });
        redraw_preferences(cx, window);

        let strings = cx.update(|cx| cx.global::<I18nManager>().strings().clone());
        let rows = image_row_children(cx, window);
        let find_row = |key: &str| -> super::PreferenceRowChildren {
            rows.iter()
                .find(|(candidate, _)| candidate == key)
                .map(|(_, bounds)| *bounds)
                .unwrap_or_else(|| panic!("{state}: row key {key} should paint its bounds, got {rows:?}"))
        };
        let dropdown_button = window
            .read_with(cx, |view, _| {
                view.dropdown_trigger_bounds.borrow()[super::DropdownSlot::Image.index()]
            })
            .expect("preferences window should be readable")
            .unwrap_or_else(|| {
                panic!(
                    "{state}: {paste_row_key} should record the preferences-image-dropdown button bounds via DropdownSlot::Image, got {rows:?}"
                )
            });
        let paste_row_frame = window
            .read_with(cx, |view, _| {
                view.tab_stops
                    .borrow()
                    .get(paste_row_frame_key)
                    .map(|stop| stop.bounds)
            })
            .expect("preferences window should be readable")
            .unwrap_or_else(|| {
                panic!(
                    "{state}: {paste_row_frame_key} should paint a row frame, got {rows:?}"
                )
            });
        let row_width = paste_row_frame.size.width.as_f32();
        assert!(
            (row_width - paste_row_width).abs() <= 0.5,
            "{state}: {paste_row_key} row width {row_width:.2}px should match the candidate-search row width {paste_row_width:.2}px even with the long PicGo label {picgo_label:?}"
        );
        let paste_row = find_row(paste_row_key);
        let paste_label_text_key = format!("{paste_row_key}:label-text");
        let paste_control_inner_key = format!("{paste_row_key}:control-inner");
        let paste_label_text = image_row_child_bounds(&rows, &paste_label_text_key, state);
        let paste_control_inner = image_row_child_bounds(&rows, &paste_control_inner_key, state);
        let paste_label_advance = window
            .update(cx, |_, window, _| {
                super::PreferencesWindow::text_advance_width(
                    &strings.preferences_image_paste_behavior,
                    window,
                    &theme,
                    &ui_font,
                )
            })
            .expect("preferences window should be updateable");
        let picgo_advance = window
            .update(cx, |_, window, _| {
                super::PreferencesWindow::text_advance_width(
                    &strings.preferences_picgo_server_url,
                    window,
                    &theme,
                    &ui_font,
                )
            })
            .expect("preferences window should be updateable");
        assert!(
            paste_label_advance > 0.0,
            "{state}: {paste_row_key}: label text {label:?} should measure to a positive width, got {paste_label_advance:.2}px",
            label = strings.preferences_image_paste_behavior,
        );
        assert!(
            picgo_advance > 0.0,
            "{state}: preference-row:image-picgo-url label text {label:?} should measure to a positive width, got {picgo_advance:.2}px",
            label = strings.preferences_picgo_server_url,
        );
        assert!(
            paste_label_advance + IMAGE_ROW_GAP + widest_trigger <= row_width,
            "{state}: {paste_row_key}: label text {label:?} with advance {paste_label_advance:.2}px should fit beside the measured widest trigger {widest_trigger:.2}px within the row width {row_width:.2}px",
            label = strings.preferences_image_paste_behavior,
        );
        assert!(
            paste_label_advance + IMAGE_ROW_GAP + IMAGE_CONTROL_MIN_WIDTH > row_width,
            "{state}: {paste_row_key}: label text {label:?} with advance {paste_label_advance:.2}px should not fit beside IMAGE_CONTROL_MIN_WIDTH {IMAGE_CONTROL_MIN_WIDTH:.2}px within the row width {row_width:.2}px",
            label = strings.preferences_image_paste_behavior,
        );
        assert!(
            picgo_advance > paste_label_advance,
            "{state}: preference-row:image-picgo-url label text {picgo_label:?} with advance {picgo_advance:.2}px should exceed {paste_row_key} label text {paste_label:?} with advance {paste_label_advance:.2}px",
            picgo_label = strings.preferences_picgo_server_url,
            paste_label = strings.preferences_image_paste_behavior,
        );
        assert!(
            picgo_advance + IMAGE_ROW_GAP + widest_trigger > row_width,
            "{state}: preference-row:image-picgo-url label text {picgo_label:?} with advance {picgo_advance:.2}px should overflow the row width {row_width:.2}px when paired with the widest trigger {widest_trigger:.2}px",
            picgo_label = strings.preferences_picgo_server_url,
        );
        assert!(
            paste_row.label.size.width >= px(paste_label_advance) - px(0.5),
            "{state}: {paste_row_key}:label wrapper {label:?} should accommodate the measured label advance {paste_label_advance:.2}px",
            label = paste_row.label,
        );
        assert!(
            paste_label_text.left() >= paste_row.label.left() - px(0.5)
                && paste_label_text.right() <= paste_row.label.right() + px(0.5)
                && paste_label_text.top() >= paste_row.label.top() - px(0.5)
                && paste_label_text.bottom() <= paste_row.label.bottom() + px(0.5),
            "{state}: {paste_row_key}:label-text bounds {paste_label_text:?} should paint inside label wrapper {label:?}",
            label = paste_row.label,
        );
        assert!(
            paste_control_inner.left() >= paste_row.control.left() - px(0.5)
                && paste_control_inner.right() <= paste_row.control.right() + px(0.5)
                && paste_control_inner.top() >= paste_row.control.top() - px(0.5)
                && paste_control_inner.bottom() <= paste_row.control.bottom() + px(0.5),
            "{state}: {paste_row_key}:control-inner bounds {paste_control_inner:?} should paint inside control wrapper {control:?}",
            control = paste_row.control,
        );
        assert!(
            paste_row.control.left() >= paste_row.label.right() + px(IMAGE_ROW_GAP) - px(0.5),
            "{state}: {paste_row_key}:control wrapper {control:?} should start at least {gap}px after label wrapper {label:?}",
            control = paste_row.control,
            label = paste_row.label,
            gap = IMAGE_ROW_GAP,
        );
        assert!(
            paste_row.control.size.width + px(0.5) >= px(widest_trigger),
            "{state}: {paste_row_key}:control width {control:?} should cover the measured trigger width {widest_trigger:.2}px",
            control = paste_row.control.size.width,
        );
        assert!(
            paste_row.control.size.width <= px(row_width - paste_label_advance - IMAGE_ROW_GAP) + px(0.5),
            "{state}: {paste_row_key}:control width {control:?} should not exceed the available width from row width {row_width:.2}px and label advance {paste_label_advance:.2}px",
            control = paste_row.control.size.width,
        );
        assert!(
            dropdown_button.left() >= paste_label_text.right() + px(IMAGE_ROW_GAP) - px(0.5),
            "{state}: {paste_row_key}:dropdown button {dropdown_button:?} should start at least {gap}px after label-text {label_text:?}",
            dropdown_button = dropdown_button,
            label_text = paste_label_text,
            gap = IMAGE_ROW_GAP,
        );
        assert!(
            dropdown_button.left() >= paste_row.label.right() + px(IMAGE_ROW_GAP) - px(0.5),
            "{state}: {paste_row_key}:dropdown button {dropdown_button:?} should start at least {gap}px after label wrapper {label:?}",
            dropdown_button = dropdown_button,
            label = paste_row.label,
            gap = IMAGE_ROW_GAP,
        );
        assert!(
            dropdown_button.size.width + px(0.5) >= px(widest_trigger),
            "{state}: {paste_row_key}:dropdown button width {dropdown_width:?} should cover the measured widest trigger {widest_trigger:.2}px",
            dropdown_width = dropdown_button.size.width,
        );
        assert!(
            dropdown_button.size.width <= px(row_width - paste_label_advance - IMAGE_ROW_GAP) + px(0.5),
            "{state}: {paste_row_key}:dropdown button width {dropdown_width:?} should not exceed the available width from row width {row_width:.2}px and label advance {paste_label_advance:.2}px",
            dropdown_width = dropdown_button.size.width,
        );
        assert!(
            dropdown_button.left() >= paste_row.control.left() - px(0.5)
                && dropdown_button.right() <= paste_row.control.right() + px(0.5)
                && dropdown_button.top() >= paste_row.control.top() - px(0.5)
                && dropdown_button.bottom() <= paste_row.control.bottom() + px(0.5),
            "{state}: {paste_row_key}:dropdown button bounds {dropdown_button:?} should paint inside control wrapper {control:?}",
            control = paste_row.control,
        );
        assert!(
            dropdown_button.left() >= paste_row_frame.left() - px(0.5)
                && dropdown_button.right() <= paste_row_frame.right() + px(0.5)
                && dropdown_button.top() >= paste_row_frame.top() - px(0.5)
                && dropdown_button.bottom() <= paste_row_frame.bottom() + px(0.5),
            "{state}: {paste_row_key}:dropdown button bounds {dropdown_button:?} should paint inside row frame {row_frame:?}",
            row_frame = paste_row_frame,
        );
        assert!(
            dropdown_button.right().as_f32() >= paste_row.control.right().as_f32() - 0.5
                && dropdown_button.right().as_f32() <= paste_row.control.right().as_f32() + 0.5,
            "{state}: {paste_row_key}:dropdown button right edge {button_right:?} should match control wrapper right edge {control_right:?}",
            button_right = dropdown_button.right(),
            control_right = paste_row.control.right(),
        );
        let viewport = window
            .read_with(cx, |view, _| view.page_scroll_handle("preferences-image-scroll").bounds())
            .expect("preferences window should be readable");
        for (row_name, bounds) in [
            ("paste row frame", paste_row_frame),
            ("paste label wrapper", paste_row.label),
            ("paste control wrapper", paste_row.control),
            ("paste label-text", paste_label_text),
            ("paste control-inner", paste_control_inner),
            ("dropdown button", dropdown_button),
        ] {
            assert!(
                bounds.left() >= viewport.left() - px(0.5)
                    && bounds.right() <= viewport.right() + px(0.5)
                    && bounds.top() >= viewport.top() - px(0.5)
                    && bounds.bottom() <= viewport.bottom() + px(0.5),
                "{state}: {row_name} bounds {bounds:?} should stay inside the preferences-image-scroll viewport {viewport:?}"
            );
        }

        let switch_row_specs = [
            (
                format!(
                    "preference-row:switch:{}",
                    strings.preferences_reveal_image_source_on_click
                ),
                "prefs-tab-image-reveal-on-click",
            ),
            (
                format!(
                    "preference-row:switch:{}",
                    strings.preferences_reveal_diagram_source_on_double_click
                ),
                "prefs-tab-image-reveal-diagram-source",
            ),
        ];
        for (switch_row_key, switch_row_frame_key) in switch_row_specs {
            let switch_row = find_row(&switch_row_key);
            let switch_label_text = image_row_child_bounds(&rows, &format!("{switch_row_key}:label-text"), state);
            let switch_control_inner = image_row_child_bounds(&rows, &format!("{switch_row_key}:control-inner"), state);
            let switch_row_frame = window
                .read_with(cx, |view, _| {
                    view.tab_stops
                        .borrow()
                        .get(switch_row_frame_key)
                        .map(|stop| stop.bounds)
                })
                .expect("preferences window should be readable")
                .unwrap_or_else(|| {
                    panic!(
                        "{state}: {switch_row_frame_key} should paint a row frame, got {rows:?}"
                    )
                });
            assert!(
                switch_row.label.left().as_f32() >= paste_row.label.left().as_f32() - 0.5
                    && switch_row.label.left().as_f32() <= paste_row.label.left().as_f32() + 0.5,
                "{state}: {switch_row_key}:label left edge {switch_left:?} should match {paste_row_key}:label left edge {paste_left:?}",
                switch_left = switch_row.label.left(),
                paste_left = paste_row.label.left(),
            );
            assert!(
                switch_control_inner.right().as_f32() >= paste_control_inner.right().as_f32() - 0.5
                    && switch_control_inner.right().as_f32() <= paste_control_inner.right().as_f32() + 0.5,
                "{state}: {switch_row_key}:control-inner right edge {switch_right:?} should match {paste_row_key}:control-inner right edge {paste_right:?}",
                switch_right = switch_control_inner.right(),
                paste_right = paste_control_inner.right(),
            );
            assert!(
                switch_control_inner.right().as_f32() >= dropdown_button.right().as_f32() - 0.5
                    && switch_control_inner.right().as_f32() <= dropdown_button.right().as_f32() + 0.5,
                "{state}: {switch_row_key}:control-inner right edge {switch_right:?} should match {paste_row_key}:dropdown button right edge {dropdown_right:?}",
                switch_right = switch_control_inner.right(),
                dropdown_right = dropdown_button.right(),
            );
            assert!(
                switch_row.control.left() >= switch_row.label.right() + px(IMAGE_ROW_GAP) - px(0.5),
                "{state}: {switch_row_key}:control wrapper {control:?} should start at least {gap}px after label wrapper {label:?}",
                control = switch_row.control,
                label = switch_row.label,
                gap = IMAGE_ROW_GAP,
            );
            for (row_name, bounds) in [
                ("switch row frame", switch_row_frame),
                ("switch label wrapper", switch_row.label),
                ("switch control wrapper", switch_row.control),
                ("switch label-text", switch_label_text),
                ("switch control-inner", switch_control_inner),
            ] {
                assert!(
                    bounds.left() >= viewport.left() - px(0.5)
                        && bounds.right() <= viewport.right() + px(0.5)
                        && bounds.top() >= viewport.top() - px(0.5)
                        && bounds.bottom() <= viewport.bottom() + px(0.5),
                    "{state}: {switch_row_key}: {row_name} bounds {bounds:?} should stay inside the preferences-image-scroll viewport {viewport:?}"
                );
            }
        }
    }

    /// Walks the category list to the Image page after `prepare` has installed
    /// whatever strings the test needs, then returns the preference window.
    fn open_image_page(
        cx: &mut TestAppContext,
        preferences: AppPreferences,
        prepare: impl FnOnce(&mut I18nManager),
    ) -> WindowHandle<PreferencesWindow> {
        open_image_page_with_size(cx, preferences, prepare, gpui::size(px(720.0), px(480.0)))
    }

    fn open_image_page_with_size(
        cx: &mut TestAppContext,
        preferences: AppPreferences,
        prepare: impl FnOnce(&mut I18nManager),
        bounds_size: Size<Pixels>,
    ) -> WindowHandle<PreferencesWindow> {
        open_image_page_inner(cx, preferences, prepare, bounds_size, true)
    }

    fn open_image_page_events_only(
        cx: &mut TestAppContext,
        preferences: AppPreferences,
        prepare: impl FnOnce(&mut I18nManager),
        bounds_size: Size<Pixels>,
    ) -> WindowHandle<PreferencesWindow> {
        open_image_page_inner(cx, preferences, prepare, bounds_size, false)
    }

    fn open_image_page_inner(
        cx: &mut TestAppContext,
        preferences: AppPreferences,
        prepare: impl FnOnce(&mut I18nManager),
        bounds_size: Size<Pixels>,
        draw: bool,
    ) -> WindowHandle<PreferencesWindow> {
        init_preferences_test_app(cx);
        let window = cx.update(|cx| {
            let bounds = Bounds::centered(None, bounds_size, cx);
            let window_title = gpui::SharedString::from("Velotype - Preferences");
            let handle = cx
                .open_window(
                    crate::window_chrome::velotype_window_options(window_title, bounds),
                    move |_window, cx| {
                        cx.new(move |cx| PreferencesWindow::new(preferences, default_theme_options(), cx))
                    },
                )
                .expect("preferences window should open");

            handle
                .update(cx, |preferences, window, cx| {
                    crate::ime::install_window_input_filter(window);
                    window.activate_window();
                    preferences.focus_handle.focus(window, cx);
                    cx.observe_window_activation(window, |preferences, window, cx| {
                        if window.is_window_active() {
                            preferences.update_file_associations(false, window, cx);
                        }
                    })
                    .detach();
                    preferences.update_file_associations(false, window, cx);
                })
                .expect("newly opened preferences window should be updateable");

            bind_preferences_keys(cx);
            crate::components::single_line_input::install_keybindings(cx);
            handle
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let manager = cx.global_mut::<I18nManager>();
            prepare(manager);
        });
        for _ in 0..3 {
            cx.dispatch_keystroke(window.into(), Keystroke::parse("down").unwrap());
            cx.run_until_parked();
        }
        assert_eq!(nav_of(cx, window), PreferencesNav::Image);
        if draw {
            redraw_preferences(cx, window);
        }
        window
    }

    /// A longer dropdown value from an imported language pack must truncate
    /// inside the trigger: the control stays inside the row's right edge while
    /// the label column shrinks instead of pushing it out.
    #[gpui::test]
    async fn preferences_image_rows_truncate_long_imported_value(cx: &mut TestAppContext) {
        let window = open_image_page(
            cx,
            AppPreferences {
                image_paste_behavior: ImagePasteBehavior::CopyToNamedAssetsFolder,
                ..AppPreferences::default()
            },
            |manager| {
                manager.rewrite_strings_for_test(|strings| {
                    strings.preferences_image_paste_copy_to_named_assets_folder =
                        "Copy pasted images into the project's named assets subfolder with a very long suffix"
                            .into();
                    strings.preferences_reveal_diagram_source_on_double_click =
                        "Reveal the Markdown source on double-click for every image and diagram block"
                            .into();
                });
            },
        );

        assert_image_row_bounds(
            cx,
            "imported-long-locale",
            window,
            &[
                "preference-row:image-paste-behavior",
                "preference-row:switch:Reveal image source on click",
                "preference-row:switch:Reveal the Markdown source on double-click for every image and diagram block",
            ],
            &[
                "prefs-tab-image-paste-action",
                "prefs-tab-image-reveal-on-click",
                "prefs-tab-image-reveal-diagram-source",
            ],
        );
    }

    /// Every Image row, in every paste-behavior state, must fit inside the
    /// `preferences-image-scroll` content box: the row's own bounds and both of
    /// its painted children stay between the scroller's left and right edges,
    /// with the label column and the control column aligned across rows.
    #[gpui::test]
    async fn preferences_image_rows_stay_inside_scroll_viewport(cx: &mut TestAppContext) {
        for behavior in [
            ImagePasteBehavior::None,
            ImagePasteBehavior::CopyToAssetsFolder,
            ImagePasteBehavior::CopyToNamedAssetsFolder,
            ImagePasteBehavior::UsePicGo,
        ] {
            let window = open_image_page_with_size(
                cx,
                AppPreferences {
                    image_paste_behavior: behavior,
                    ..AppPreferences::default()
                },
                |_| {},
                gpui::size(px(960.0), px(600.0)),
            );
            let strings = cx.update(|cx| cx.global::<I18nManager>().strings().clone());
            let mut row_keys = vec![
                "preference-row:image-paste-behavior",
                "preference-row:switch:Reveal image source on click",
                "preference-row:switch:Reveal Markdown source on double-click",
            ];
            let mut tab_keys = vec![
                "prefs-tab-image-paste-action",
                "prefs-tab-image-reveal-on-click",
                "prefs-tab-image-reveal-diagram-source",
            ];
            if behavior == ImagePasteBehavior::UsePicGo {
                row_keys.insert(0, "preference-row:image-picgo-url");
                tab_keys.insert(0, "prefs-tab-image-picgo-url");
            }

            assert_image_row_bounds(cx, &format!("{behavior:?}"), window, &row_keys, &tab_keys);

            if behavior == ImagePasteBehavior::UsePicGo {
                assert!(
                    strings.preferences_picgo_server_url.starts_with("PicGo"),
                    "expected the localized PicGo URL label, got {:?}",
                    strings.preferences_picgo_server_url
                );
            }
        }
    }

    #[gpui::test]
    async fn preferences_image_row_child_bounds_stay_inside_their_widgets(cx: &mut TestAppContext) {
        init_preferences_test_app(cx);
        let theme = cx.update(|cx| cx.global::<ThemeManager>().current().clone());
        let ui_font = cx.update(|cx| FontSettings::ui_font(cx));

        let assert_rows = |
            cx: &mut TestAppContext,
            state: &str,
            behavior: ImagePasteBehavior,
            window: WindowHandle<PreferencesWindow>,
            strings: crate::i18n::I18nStrings,
            strict_truncation: bool,
        | {
            let mut row_specs = vec![
                (
                    "preference-row:image-paste-behavior".to_string(),
                    strings.preferences_image_paste_behavior.clone(),
                    "prefs-tab-image-paste-action",
                ),
                (
                    format!(
                        "preference-row:switch:{}",
                        strings.preferences_reveal_image_source_on_click
                    ),
                    strings.preferences_reveal_image_source_on_click.clone(),
                    "prefs-tab-image-reveal-on-click",
                ),
                (
                    format!(
                        "preference-row:switch:{}",
                        strings.preferences_reveal_diagram_source_on_double_click
                    ),
                    strings.preferences_reveal_diagram_source_on_double_click.clone(),
                    "prefs-tab-image-reveal-diagram-source",
                ),
            ];
            if behavior == ImagePasteBehavior::UsePicGo {
                row_specs.push((
                    "preference-row:image-picgo-url".to_string(),
                    strings.preferences_picgo_server_url.clone(),
                    "prefs-tab-image-picgo-url",
                ));
            }

            let children = image_row_children(cx, window);
            let find_bounds = |key: &str| -> super::PreferenceRowChildren {
                children
                    .iter()
                    .find(|(candidate, _)| candidate == key)
                    .map(|(_, bounds)| *bounds)
                    .unwrap_or_else(|| {
                        panic!("{state}: row key {key} should paint its bounds, got {children:?}")
                    })
            };
            let rows: Vec<(String, super::PreferenceRowChildren)> = row_specs
                .iter()
                .map(|(key, _, _)| (key.clone(), find_bounds(key)))
                .collect();

            let viewport = window
                .read_with(cx, |view, _| {
                    view.page_scroll_handle("preferences-image-scroll").bounds()
                })
                .expect("preferences window should be readable");
            assert!(
                viewport.size.width > px(0.0),
                "{state}: scroller {viewport:?} should have painted"
            );

            let row_bounds: Vec<Bounds<Pixels>> = row_specs
                .iter()
                .map(|(_, _, key)| {
                    window
                        .read_with(cx, |view, _| {
                            view.tab_stops.borrow().get(*key).map(|stop| stop.bounds)
                        })
                        .expect("preferences window should be readable")
                        .unwrap_or_else(|| panic!("{state}: {key} should paint a tab stop"))
                })
                .collect();
            assert_eq!(
                rows.len(),
                row_bounds.len(),
                "{state}: row key list and tab-stop list should stay aligned"
            );

            let mut label_advances = BTreeMap::new();
            let picgo_label_advance = window
                .update(cx, |_, window, _| {
                    super::PreferencesWindow::text_advance_width(
                        strings.preferences_picgo_server_url.as_str(),
                        window,
                        &theme,
                        &ui_font,
                    )
                })
                .expect("preferences window should be updateable");
            let mut max_label_advance = picgo_label_advance;
            for option_label in super::PreferencesWindow::image_paste_option_labels(&strings) {
                let option_advance = window
                    .update(cx, |_, window, _| {
                        super::PreferencesWindow::text_advance_width(
                            &option_label,
                            window,
                            &theme,
                            &ui_font,
                        )
                    })
                    .expect("preferences window should be updateable");
                max_label_advance = max_label_advance.max(option_advance);
            }
            let mut paste_required = None;
            for ((key, row), (_, label, _)) in rows.iter().zip(row_specs.iter()) {
                let advance = window
                    .update(cx, |_, window, _| {
                        super::PreferencesWindow::text_advance_width(
                            label,
                            window,
                            &theme,
                            &ui_font,
                        )
                    })
                    .expect("preferences window should be updateable");
                assert!(
                    advance > 0.0,
                    "{state}: {key}: label advance {advance:?} should be positive"
                );
                label_advances.insert(key.clone(), advance);
                max_label_advance = max_label_advance.max(advance);

                if strict_truncation {
                    assert!(
                        row.label.size.width < px(advance) - px(0.5),
                        "{state}: {key}: label wrapper width {wrapper_width:?} should be strictly smaller than measured advance {advance:?}",
                        wrapper_width = row.label.size.width,
                    );
                } else {
                    assert!(
                        row.label.size.width >= px(advance) - px(0.5),
                        "{state}: {key}: label wrapper width {wrapper_width:?} should accommodate measured advance {advance:?}",
                        wrapper_width = row.label.size.width,
                    );
                }

                if key == "preference-row:image-paste-behavior" {
                    let option_label = super::PreferencesWindow::image_paste_behavior_label(
                        behavior,
                        &strings,
                    );
                    let option_advance = window
                        .update(cx, |_, window, _| {
                            super::PreferencesWindow::text_advance_width(
                                &option_label,
                                window,
                                &theme,
                                &ui_font,
                            )
                        })
                        .expect("preferences window should be updateable");
                    let required = option_advance
                        + 2.0 * IMAGE_TRIGGER_PADDING_X
                        + IMAGE_TRIGGER_GAP
                        + IMAGE_TRIGGER_CARET_WIDTH
                        + 2.0 * theme.dimensions.dialog_border_width;
                    paste_required = Some(required);
                    if row_bounds[0].size.width + px(0.5)
                        >= px(max_label_advance + IMAGE_ROW_GAP + required)
                    {
                        assert!(
                            row.control.size.width + px(0.5) >= px(required),
                            "{state}: {key}: control wrapper width {control_width:?} should match the trigger's natural width requirement {required:?}",
                            control_width = row.control.size.width,
                        );
                    } else {
                        assert!(
                            row.control.size.width + px(0.5)
                                >= px(IMAGE_CONTROL_MIN_WIDTH.min((row_bounds[0].size.width * 0.5).into())),
                            "{state}: {key}: control wrapper width {control_width:?} should stay above the clamped minimum for row width {row_width:?}",
                            control_width = row.control.size.width,
                            row_width = row_bounds[0].size.width,
                        );
                    }
                }
            }

            let _paste_required = paste_required.expect("paste behavior row should be present");
            let row_keys: Vec<&str> = row_specs.iter().map(|(key, _, _)| key.as_str()).collect();
            let tab_keys: Vec<&str> = row_specs.iter().map(|(_, _, key)| *key).collect();
            assert_image_row_bounds(cx, state, window, &row_keys, &tab_keys);
        };

        for behavior in [
            ImagePasteBehavior::None,
            ImagePasteBehavior::CopyToNamedAssetsFolder,
            ImagePasteBehavior::UsePicGo,
        ] {
            let state = format!("{behavior:?}");
            let window = open_image_page_with_size(
                cx,
                AppPreferences {
                    image_paste_behavior: behavior,
                    ..AppPreferences::default()
                },
                |_| {},
                gpui::size(px(960.0), px(600.0)),
            );
            let strings = cx.update(|cx| cx.global::<I18nManager>().strings().clone());
            assert_rows(cx, &state, behavior, window, strings, false);
        }

        let imported_state = "imported-long-locale";
        let window = open_image_page_with_size(
            cx,
            AppPreferences {
                image_paste_behavior: ImagePasteBehavior::CopyToNamedAssetsFolder,
                ..AppPreferences::default()
            },
            |manager| {
                manager.rewrite_strings_for_test(|strings| {
                    strings.preferences_image_paste_behavior =
                        "Choose how pasted images are stored in the workspace, with a deliberately overlong imported label that must truncate inside the row".into();
                    strings.preferences_image_paste_copy_to_named_assets_folder =
                        "Copy pasted images into the project's named assets subfolder with an imported locale label that is far too long for the panel".into();
                    strings.preferences_reveal_image_source_on_click =
                        "Reveal the image source on click using a translated label that exceeds the row budget by a wide margin".into();
                    strings.preferences_reveal_diagram_source_on_double_click =
                        "Reveal the diagram source on double-click using a translated label that also exceeds the row budget by a wide margin".into();
                });
            },
            gpui::size(px(960.0), px(600.0)),
        );
        let strings = cx.update(|cx| cx.global::<I18nManager>().strings().clone());
        assert_rows(
            cx,
            imported_state,
            ImagePasteBehavior::CopyToNamedAssetsFolder,
            window,
            strings,
            true,
        );
    }

    /// Whether the shortcuts page painted a debug selector, queried through
    /// the gpui visual test harness's rendered-frame selector registry.
    fn selector_rendered(
        cx: &TestAppContext,
        window: WindowHandle<PreferencesWindow>,
        selector: &'static str,
    ) -> bool {
        let any: gpui::AnyWindowHandle = window.into();
        let mut visual = gpui::VisualTestContext::from_window(any, cx);
        visual.debug_bounds(selector).is_some()
    }

    /// Window-space bounds of a painted debug selector in the rendered frame.
    fn selector_bounds(
        cx: &TestAppContext,
        window: WindowHandle<PreferencesWindow>,
        selector: &'static str,
    ) -> Option<Bounds<Pixels>> {
        let any: gpui::AnyWindowHandle = window.into();
        let mut visual = gpui::VisualTestContext::from_window(any, cx);
        visual.debug_bounds(selector)
    }

    /// Whether a shortcut chip's remove control is painted in its revealed
    /// state, queried through the `on`/`off` debug selectors the button paints.
    fn shortcut_remove_state_selector(revealed: bool) -> &'static str {
        Box::leak(
            format!(
                "{SHORTCUT_REMOVE_DEBUG_PREFIX}{}",
                if revealed { "on" } else { "off" }
            )
            .into_boxed_str(),
        )
    }

    /// Debug-selector id of one rendered chip's keystroke label.
    fn shortcut_label_selector(row: usize, key_index: usize) -> &'static str {
        Box::leak(format!("shortcut-label:{row}:{key_index}").into_boxed_str())
    }

    /// Debug-selector id of one rendered row's command label.
    fn shortcut_command_label_selector(row: usize) -> &'static str {
        Box::leak(format!("shortcut-command-label:{row}").into_boxed_str())
    }

    /// Debug-selector id of the shortcuts page's scroll viewport.
    fn shortcuts_scroll_viewport_selector() -> &'static str {
        ScrollRegion::Page(PreferencesNav::Shortcuts).id()
    }

    /// Painted bounds of the shortcuts page's scroll viewport, asserting it has
    /// a non-zero size so child bounds can be compared against it.
    fn shortcuts_viewport_bounds(
        cx: &TestAppContext,
        window: WindowHandle<PreferencesWindow>,
    ) -> Bounds<Pixels> {
        let selector = shortcuts_scroll_viewport_selector();
        let bounds = selector_bounds(cx, window, selector)
            .unwrap_or_else(|| panic!("shortcuts scroll viewport {selector} should be painted"));
        assert!(
            bounds.size.width > px(0.0) && bounds.size.height > px(0.0),
            "shortcuts scroll viewport {selector} should have a non-zero painted size, got {bounds:?}"
        );
        bounds
    }

    /// Scrolls the shortcuts page's own scroll handle vertically until `selector`
    /// sits inside the painted scroll viewport, leaving the horizontal offset at
    /// zero. Returns the chip's painted bounds after the scroll has been drawn.
    fn shortcut_chip_viewport_scroll_to_chip(
        cx: &mut TestAppContext,
        window: WindowHandle<PreferencesWindow>,
        selector: &'static str,
    ) -> Bounds<Pixels> {
        for _ in 0..16 {
            let viewport = selector_bounds(cx, window, shortcuts_scroll_viewport_selector())
                .unwrap_or_else(|| panic!("shortcuts scroll viewport should be painted"));
            let bounds = selector_bounds(cx, window, selector)
                .unwrap_or_else(|| panic!("{selector} should be laid out and painted"));
            if bounds.top() >= viewport.top() && bounds.bottom() <= viewport.bottom() {
                return bounds;
            }
            let delta = if bounds.bottom() > viewport.bottom() {
                viewport.bottom() - bounds.bottom()
            } else {
                viewport.top() - bounds.top()
            };
            window
                .update(cx, |view, _window, _cx| {
                    let handle = view.page_scroll_handle(shortcuts_scroll_viewport_selector());
                    let offset = handle.offset();
                    handle.set_offset(Point::new(offset.x, offset.y + delta));
                })
                .expect("preferences window should be updateable");
            redraw_preferences(cx, window);
        }
        let viewport = selector_bounds(cx, window, shortcuts_scroll_viewport_selector())
            .expect("shortcuts scroll viewport should be painted");
        let bounds = selector_bounds(cx, window, selector)
            .unwrap_or_else(|| panic!("{selector} should be laid out and painted"));
        assert!(
            bounds.top() >= viewport.top() && bounds.bottom() <= viewport.bottom(),
            "{selector} bounds {bounds:?} should scroll into the scroll viewport {viewport:?}"
        );
        bounds
    }

    /// Debug-selector id of one rendered Record button.
    fn shortcut_record_button_selector(row: usize) -> &'static str {
        Box::leak(format!("preferences-shortcut-record-row-{row}").into_boxed_str())
    }

    /// Debug-selector id of one rendered Reset button.
    fn shortcut_reset_button_selector(row: usize) -> &'static str {
        Box::leak(format!("preferences-shortcut-reset-row-{row}").into_boxed_str())
    }

    /// Debug-selector id of one rendered chip's remove control.
    fn shortcut_remove_selector(row: usize, key_index: usize) -> &'static str {
        Box::leak(format!("preferences-shortcut-remove-{row}-{key_index}").into_boxed_str())
    }

    /// Opens the preferences window and walks to the shortcuts page, leaving
    /// the draft config untouched so each test starts from platform defaults.
    fn open_shortcuts_page(cx: &mut TestAppContext) -> WindowHandle<PreferencesWindow> {
        open_shortcuts_page_with_size(cx, gpui::size(px(720.0), px(480.0)))
    }

    /// Opens the preferences window at `window_size` and walks to the shortcuts page.
    fn open_shortcuts_page_with_size(
        cx: &mut TestAppContext,
        window_size: Size<Pixels>,
    ) -> WindowHandle<PreferencesWindow> {
        init_preferences_test_app(cx);
        let window = cx.update(|cx| {
            let bounds = Bounds::centered(None, window_size, cx);
            let window_title = gpui::SharedString::from("Velotype - Preferences");
            let handle = cx
                .open_window(
                    crate::window_chrome::velotype_window_options(window_title, bounds),
                    move |_window, cx| {
                        cx.new(|cx| {
                            PreferencesWindow::new(
                                AppPreferences::default(),
                                default_theme_options(),
                                cx,
                            )
                        })
                    },
                )
                .expect("preferences window should open");
            handle
                .update(cx, |preferences, window, cx| {
                    crate::ime::install_window_input_filter(window);
                    window.activate_window();
                    preferences.focus_handle.focus(window, cx);
                })
                .expect("newly opened preferences window should be updateable");
            bind_preferences_keys(cx);
            crate::components::single_line_input::install_keybindings(cx);
            handle
        });
        cx.run_until_parked();
        redraw_preferences(cx, window);

        window
            .update(cx, |view, window, cx| window.focus(&view.focus_handle, cx))
            .expect("preferences window should be updateable");
        let nav = PreferencesWindow::nav_order();
        let steps = nav
            .iter()
            .position(|entry| *entry == PreferencesNav::Shortcuts)
            .expect("shortcuts is a nav category");
        for _ in 0..steps {
            cx.dispatch_keystroke(window.into(), Keystroke::parse("down").unwrap());
            cx.run_until_parked();
        }
        assert_eq!(
            window
                .read_with(cx, |view, _| view.nav)
                .expect("preferences window should be readable"),
            PreferencesNav::Shortcuts,
            "down should land on the shortcuts page"
        );
        redraw_preferences(cx, window);
        window
    }

    /// Opens the preferences window in a viewport large enough that a whole
    /// shortcut row - its label, chips, and record/reset buttons - fits inside
    /// the window, so pointer events at the chip's center can reach it.
    fn open_shortcuts_page_roomy(
        cx: &mut TestAppContext,
    ) -> WindowHandle<PreferencesWindow> {
        open_shortcuts_page_with_size(cx, gpui::size(px(1280.0), px(900.0)))
    }

    /// Scrolls the shortcuts page so `row`'s painted frame sits inside the page
    /// viewport, and asserts the row's painted bounds fall inside the window.
    ///
    /// The shortcut rows sit far down the scrolling page, so a pointer event at
    /// their raw page coordinates never reaches the chip. This drives the page's
    /// own `reveal_tab` (the same path keyboard focus uses) until the row is
    /// scrolled into the viewport, then returns the row's bounds.
    fn reveal_shortcut_row(
        cx: &mut TestAppContext,
        window: WindowHandle<PreferencesWindow>,
        row: usize,
    ) -> Bounds<Pixels> {
        let row_key = format!("prefs-tab-shortcut-{row}-record");
        window
            .update(cx, |view, _window, _cx| view.reveal_tab(&row_key))
            .expect("preferences window should be updateable");
        redraw_preferences(cx, window);
        window
            .read_with(cx, |view, _| view.tab_stops.borrow().get(&row_key).map(|stop| stop.bounds))
            .expect("preferences window should be readable")
            .unwrap_or_else(|| panic!("{row_key} should paint a tab stop"))
    }

    /// The window-local viewport that pointer events are dispatched in:
    /// origin `(0, 0)` and the window's content size.
    fn preferences_window_bounds(
        cx: &mut TestAppContext,
        window: WindowHandle<PreferencesWindow>,
    ) -> Bounds<Pixels> {
        window
            .update(cx, |_, window, _| {
                Bounds::new(Point::default(), window.viewport_size())
            })
            .expect("preferences window should be updateable")
    }

    /// Bounds of a painted selector, asserting it lies inside the window bounds so
    /// pointer events at its center can actually reach it.
    fn visible_selector_bounds(
        cx: &TestAppContext,
        window: WindowHandle<PreferencesWindow>,
        window_bounds: Bounds<Pixels>,
        selector: &'static str,
        subject: &str,
    ) -> Bounds<Pixels> {
        let bounds = selector_bounds(cx, window, selector)
            .unwrap_or_else(|| panic!("{subject} {selector} should be laid out and painted"));
        assert!(
            bounds.left() >= window_bounds.left()
                && bounds.right() <= window_bounds.right()
                && bounds.top() >= window_bounds.top()
                && bounds.bottom() <= window_bounds.bottom(),
            "{subject} {selector} bounds {bounds:?} should lie inside window bounds {window_bounds:?}"
        );
        bounds
    }

    /// Debug-selector id of one rendered shortcut row's frame.
    fn shortcut_row_selector(row: usize) -> &'static str {
        Box::leak(format!("shortcut-row:{row}").into_boxed_str())
    }

    /// Bounds of a shortcut row's painted frame, asserting it lies inside the
    /// window viewport so a pointer event at the chip's center can reach it.
    fn shortcut_row_bounds(
        cx: &TestAppContext,
        window: WindowHandle<PreferencesWindow>,
        row: usize,
        window_bounds: Bounds<Pixels>,
    ) -> Bounds<Pixels> {
        let selector = shortcut_row_selector(row);
        let bounds = selector_bounds(cx, window, selector)
            .unwrap_or_else(|| panic!("shortcut row {row} ({selector}) should be laid out and painted"));
        assert!(
            bounds.left() >= window_bounds.left()
                && bounds.right() <= window_bounds.right()
                && bounds.top() >= window_bounds.top()
                && bounds.bottom() <= window_bounds.bottom(),
            "shortcut row {row} bounds {bounds:?} should lie inside window bounds {window_bounds:?}"
        );
        bounds
    }

    /// Whether `row`'s keystroke chip currently owns the hovered-chip state.
    fn shortcut_chip_hovered(
        cx: &TestAppContext,
        window: WindowHandle<PreferencesWindow>,
    ) -> Option<(usize, usize)> {
        window
            .read_with(cx, |view, _| view.hovered_shortcut_chip)
            .expect("preferences window should be readable")
    }

    /// A point inside the window but outside `bounds`.
    fn point_outside_window(window_bounds: Bounds<Pixels>) -> Point<Pixels> {
        gpui::point(window_bounds.right() - px(2.0), window_bounds.bottom() - px(2.0))
    }

    /// Hover gating: the chip's remove control is hidden and inactive until the
    /// pointer reaches the chip, then becomes clickable, then hides again when the
    /// pointer leaves.
    #[gpui::test]
    async fn shortcut_chip_hover_gates_remove_control(cx: &mut TestAppContext) {
        use crate::components::ShortcutCommand;

        let window = open_shortcuts_page_roomy(cx);
        let command = ShortcutCommand::SaveDocument;
        let row = shortcut_row_index(command);
        let _revealed_row_bounds = reveal_shortcut_row(cx, window, row);

        let window_bounds = preferences_window_bounds(cx, window);
        let _row_bounds = shortcut_row_bounds(cx, window, row, window_bounds);
        let chip_selector = shortcut_chip_selector(row, 0);
        let chip_bounds = visible_selector_bounds(cx, window, window_bounds, chip_selector, "chip");
        let remove_selector = shortcut_remove_selector(row, 0);
        let remove_bounds =
            visible_selector_bounds(cx, window, window_bounds, remove_selector, "remove control");
        assert!(
            remove_bounds.left() >= chip_bounds.left()
                && remove_bounds.right() <= chip_bounds.right()
                && remove_bounds.top() >= chip_bounds.top()
                && remove_bounds.bottom() <= chip_bounds.bottom(),
            "remove control {remove_bounds:?} should be laid out inside chip {chip_bounds:?}"
        );

        assert_eq!(
            shortcut_chip_hovered(cx, window),
            None,
            "no chip should own hover before the pointer enters one"
        );
        assert!(
            selector_rendered(cx, window, shortcut_remove_state_selector(false)),
            "the remove control should be painted hidden/inactive before hover"
        );
        assert!(
            !selector_rendered(cx, window, shortcut_remove_state_selector(true)),
            "no remove control should be clickable before hover"
        );

        let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
        let chip_center = chip_bounds.center();
        visual.simulate_mouse_move(chip_center, None, Modifiers::none());
        redraw_preferences(cx, window);
        assert_eq!(
            shortcut_chip_hovered(cx, window),
            Some((row, 0)),
            "hovering chip {chip_selector} at {chip_center:?} should make it the hovered chip"
        );
        assert!(
            selector_rendered(cx, window, shortcut_remove_state_selector(true)),
            "the remove control should be painted visible/clickable while the chip hovers"
        );

        let away = point_outside_window(window_bounds);
        visual.simulate_mouse_move(away, None, Modifiers::none());
        redraw_preferences(cx, window);
        assert_eq!(
            shortcut_chip_hovered(cx, window),
            None,
            "leaving the chip to {away:?} should clear the hovered chip"
        );
        assert!(
            selector_rendered(cx, window, shortcut_remove_state_selector(false)),
            "the remove control should return to hidden/inactive after the pointer leaves"
        );
    }

    /// Chip children: the keystroke label and the remove control both stay inside
    /// the chip, separated by a positive gap, and the chip stays inside its row.
    #[gpui::test]
    async fn shortcut_chip_hover_children_fit_inside_chip(cx: &mut TestAppContext) {
        use crate::components::ShortcutCommand;

        let window = open_shortcuts_page_roomy(cx);
        let command = ShortcutCommand::SaveDocument;
        let row = shortcut_row_index(command);
        let _revealed_row_bounds = reveal_shortcut_row(cx, window, row);

        let window_bounds = preferences_window_bounds(cx, window);
        let row_bounds = shortcut_row_bounds(cx, window, row, window_bounds);
        let chip_selector = shortcut_chip_selector(row, 0);
        let chip_bounds = visible_selector_bounds(cx, window, window_bounds, chip_selector, "chip");
        let remove_selector = shortcut_remove_selector(row, 0);
        let remove_bounds =
            visible_selector_bounds(cx, window, window_bounds, remove_selector, "remove control");
        let label_bounds = visible_selector_bounds(
            cx,
            window,
            window_bounds,
            shortcut_label_selector(row, 0),
            "chip label",
        );

        for (name, bounds) in [("chip label", label_bounds), ("remove control", remove_bounds)] {
            assert!(
                bounds.left() >= chip_bounds.left()
                    && bounds.right() <= chip_bounds.right()
                    && bounds.top() >= chip_bounds.top()
                    && bounds.bottom() <= chip_bounds.bottom(),
                "{name} bounds {bounds:?} should lie inside chip bounds {chip_bounds:?}"
            );
        }
        assert!(
            remove_bounds.left() - label_bounds.right() >= px(1.0),
            "remove control left edge {:?} should sit a positive gap past the label right edge {:?} (no overlap)",
            remove_bounds.left(),
            label_bounds.right()
        );
        assert!(
            chip_bounds.left() >= row_bounds.left() && chip_bounds.right() <= row_bounds.right(),
            "chip bounds {chip_bounds:?} should lie inside row bounds {row_bounds:?}"
        );
    }

    /// A command with several assigned keys: every chip and every chip child stays
    /// inside the row's horizontal extent (no overflow past the row).
    #[gpui::test]
    async fn shortcut_chip_hover_multiple_keys_stay_inside_row(cx: &mut TestAppContext) {
        use crate::components::ShortcutCommand;

        let window = open_shortcuts_page_roomy(cx);
        let command = ShortcutCommand::SaveDocument;
        let keys = draft_shortcut_keys(cx, window, command);
        assert!(
            keys.len() > 1,
            "save-document should resolve multiple platform default keys"
        );
        let row = shortcut_row_index(command);
        let _revealed_row_bounds = reveal_shortcut_row(cx, window, row);

        let window_bounds = preferences_window_bounds(cx, window);
        let row_bounds = shortcut_row_bounds(cx, window, row, window_bounds);
        for key_index in 0..keys.len() {
            let chip_selector = shortcut_chip_selector(row, key_index);
            let chip_bounds =
                visible_selector_bounds(cx, window, window_bounds, chip_selector, "chip");
            let remove_selector = shortcut_remove_selector(row, key_index);
            let remove_bounds = visible_selector_bounds(
                cx,
                window,
                window_bounds,
                remove_selector,
                "remove control",
            );
            let label_bounds = visible_selector_bounds(
                cx,
                window,
                window_bounds,
                shortcut_label_selector(row, key_index),
                "chip label",
            );
            for (name, bounds) in [
                ("chip", chip_bounds),
                ("chip label", label_bounds),
                ("remove control", remove_bounds),
            ] {
                assert!(
                    bounds.left() >= row_bounds.left() && bounds.right() <= row_bounds.right(),
                    "key {key_index}: {name} bounds {bounds:?} should stay inside row bounds {row_bounds:?}"
                );
            }
        }
    }

    /// Hovers `row`'s chip at `key_index`, then delivers a real pointer click
    /// at the revealed remove control's center.
    ///
    /// At the production 720x480 window the row's painted frame extends past
    /// the right edge of the window, so this asserts only that the row's
    /// vertical span lies inside the window and derives every pointer
    /// coordinate from `visible_selector_bounds` (which asserts full
    /// containment of the chip and remove control themselves).
    fn hover_chip_and_click_remove(
        cx: &mut TestAppContext,
        window: WindowHandle<PreferencesWindow>,
        row: usize,
        key_index: usize,
    ) {
        let window_bounds = preferences_window_bounds(cx, window);
        let chip_selector = shortcut_chip_selector(row, key_index);
        let chip_bounds = visible_selector_bounds(cx, window, window_bounds, chip_selector, "chip");

        {
            let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
            visual.simulate_mouse_move(chip_bounds.center(), None, Modifiers::none());
        }
        redraw_preferences(cx, window);
        assert_eq!(
            shortcut_chip_hovered(cx, window),
            Some((row, key_index)),
            "hovering chip {chip_selector} at {:?} should make it the hovered chip",
            chip_bounds.center()
        );

        let remove_selector = shortcut_remove_selector(row, key_index);
        let remove_bounds =
            visible_selector_bounds(cx, window, window_bounds, remove_selector, "remove control");
        assert!(
            remove_bounds.left() >= chip_bounds.left()
                && remove_bounds.right() <= chip_bounds.right()
                && remove_bounds.top() >= chip_bounds.top()
                && remove_bounds.bottom() <= chip_bounds.bottom(),
            "remove control {remove_bounds:?} should lie inside chip {chip_bounds:?}"
        );

        {
            let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
            visual.simulate_click(remove_bounds.center(), Modifiers::none());
        }
        redraw_preferences(cx, window);
    }

    /// Pointer click on the hovered chip's remove control removes exactly key
    /// index 0, preserving the remaining keys' order and other commands.
    #[gpui::test]
    async fn shortcut_chip_pointer_remove_click_removes_single_key(cx: &mut TestAppContext) {
        use crate::components::ShortcutCommand;

        let window = open_shortcuts_page(cx);
        let command = ShortcutCommand::SaveDocument;
        let row = shortcut_row_index(command);
        let before = draft_shortcut_keys(cx, window, command);
        assert!(
            before.len() > 1,
            "save-document should resolve multiple platform default keys"
        );
        let other_before = draft_shortcut_keys(cx, window, ShortcutCommand::OpenPreferences);

        let row_bounds = reveal_shortcut_row(cx, window, row);
        let window_bounds = preferences_window_bounds(cx, window);
        assert!(
            row_bounds.top() >= window_bounds.top()
                && row_bounds.bottom() <= window_bounds.bottom(),
            "shortcut row {row} vertical span {row_bounds:?} should lie inside window bounds {window_bounds:?}"
        );

        hover_chip_and_click_remove(cx, window, row, 0);

        assert_eq!(
            draft_shortcut_keys(cx, window, command),
            before[1..].to_vec(),
            "clicking the revealed remove control removes exactly key index 0 in order"
        );
        assert_eq!(
            draft_shortcut_keys(cx, window, ShortcutCommand::OpenPreferences),
            other_before,
            "removing a key must not touch other commands"
        );

        let remaining = before.len() - 1;
        for key_index in 0..remaining {
            assert!(
                selector_rendered(cx, window, shortcut_chip_selector(row, key_index)),
                "chip {key_index} should still render after the pointer removal"
            );
        }
        assert!(
            !selector_rendered(cx, window, shortcut_chip_selector(row, remaining)),
            "the row should not render a chip past the remaining keys"
        );
        assert_eq!(
            rendered_chip_count(cx, window, row),
            remaining,
            "the row should render one fewer chip after the pointer removal"
        );
    }

    /// After a hovered chip is removed, its stored hover index is cleared, so a
    /// chip recreated at the same (row, key) index (e.g. by Reset) renders its
    /// remove control hidden/inactive until the pointer actually hovers it.
    #[gpui::test]
    async fn shortcut_chip_pointer_remove_clears_stale_hover_for_recreated_chip(
        cx: &mut TestAppContext,
    ) {
        use crate::components::ShortcutCommand;

        let window = open_shortcuts_page(cx);
        let command = ShortcutCommand::SaveDocument;
        let row = shortcut_row_index(command);
        let before = draft_shortcut_keys(cx, window, command);
        assert!(
            before.len() > 1,
            "save-document should resolve multiple platform default keys"
        );

        let _row_bounds = reveal_shortcut_row(cx, window, row);
        hover_chip_and_click_remove(cx, window, row, 0);
        assert_eq!(
            draft_shortcut_keys(cx, window, command),
            before[1..].to_vec(),
            "clicking the revealed remove control removes key index 0"
        );

        // The pointer leaves the row after the removal: the stale hover index
        // must already have been invalidated, and no chip may own hover.
        let window_bounds = preferences_window_bounds(cx, window);
        let away = point_outside_window(window_bounds);
        {
            let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
            visual.simulate_mouse_move(away, None, Modifiers::none());
        }
        redraw_preferences(cx, window);
        assert_eq!(
            shortcut_chip_hovered(cx, window),
            None,
            "removing the hovered chip and leaving the row must leave no hovered-chip index"
        );

        // Reset rebuilds the row's chips, recreating the (row, 0) chip. The
        // pointer is not on it, so its remove control must stay hidden/inactive.
        window
            .update(cx, |view, window, cx| {
                view.reset_shortcut(command, &ClickEvent::default(), window, cx)
            })
            .expect("preferences window should be updateable");
        cx.run_until_parked();
        redraw_preferences(cx, window);

        assert_eq!(
            draft_shortcut_keys(cx, window, command),
            before,
            "reset restores the command's default keystrokes"
        );
        assert_eq!(
            shortcut_chip_hovered(cx, window),
            None,
            "a chip recreated at the old index must not inherit the stale hover"
        );
        assert!(
            selector_rendered(cx, window, shortcut_remove_state_selector(false)),
            "the recreated chip's remove control should paint hidden/inactive"
        );
        assert!(
            !selector_rendered(cx, window, shortcut_remove_state_selector(true)),
            "no recreated chip's remove control should be clickable without a live hover"
        );
    }

    /// A successful chip removal moves keyboard focus to a surviving in-row
    /// control - the row's Record tab stop - never to the removed remove control.
    #[gpui::test]
    async fn shortcut_chip_pointer_remove_focuses_row_record_stop(cx: &mut TestAppContext) {
        use crate::components::ShortcutCommand;

        let window = open_shortcuts_page(cx);
        let command = ShortcutCommand::SaveDocument;
        let row = shortcut_row_index(command);
        let before = draft_shortcut_keys(cx, window, command);
        assert!(
            before.len() > 1,
            "save-document should resolve multiple platform default keys"
        );

        let _row_bounds = reveal_shortcut_row(cx, window, row);
        hover_chip_and_click_remove(cx, window, row, 0);
        assert_eq!(
            draft_shortcut_keys(cx, window, command),
            before[1..].to_vec(),
            "clicking the revealed remove control removes key index 0"
        );

        let expected = format!("prefs-tab-shortcut-{row}-record");
        assert_eq!(
            focused_stop_key(cx, window).as_deref(),
            Some(expected.as_str()),
            "removal should move focus to the row's surviving Record tab stop"
        );
        assert!(
            !focused_stop_key(cx, window)
                .as_deref()
                .is_some_and(|key| key.contains("-remove-")),
            "focus must never stay on a removed chip's remove control"
        );
    }

    /// Pointer click on the hovered chip's remove control removes the final
    /// keystroke and leaves the command unbound rather than restoring defaults.
    #[gpui::test]
    async fn shortcut_chip_pointer_remove_last_key_unbinds(cx: &mut TestAppContext) {
        use crate::components::ShortcutCommand;

        let window = open_shortcuts_page(cx);
        let command = ShortcutCommand::SaveDocument;
        let row = shortcut_row_index(command);
        let mut remaining = draft_shortcut_keys(cx, window, command);
        assert!(
            !remaining.is_empty(),
            "save-document resolves at least one platform default"
        );
        let other_before = draft_shortcut_keys(cx, window, ShortcutCommand::OpenPreferences);

        while !remaining.is_empty() {
            let row_bounds = reveal_shortcut_row(cx, window, row);
            let window_bounds = preferences_window_bounds(cx, window);
            assert!(
                row_bounds.top() >= window_bounds.top()
                    && row_bounds.bottom() <= window_bounds.bottom(),
                "shortcut row {row} vertical span {row_bounds:?} should lie inside window bounds {window_bounds:?}"
            );

            hover_chip_and_click_remove(cx, window, row, 0);
            remaining.remove(0);
            assert_eq!(
                draft_shortcut_keys(cx, window, command),
                remaining,
                "each pointer removal leaves exactly the unremoved keys"
            );
        }

        assert!(
            draft_shortcut_keys(cx, window, command).is_empty(),
            "removing the final key leaves the command unbound instead of restoring defaults"
        );
        assert_eq!(
            draft_shortcut_keys(cx, window, ShortcutCommand::OpenPreferences),
            other_before,
            "unbinding one command must not touch other commands"
        );
        redraw_preferences(cx, window);
        assert_eq!(
            rendered_chip_count(cx, window, row),
            0,
            "an unbound row renders zero chips"
        );
        assert!(!selector_rendered(
            cx,
            window,
            shortcut_chip_selector(row, 0)
        ));
    }

    /// Pointer removal works past the row's fixed-size tab registry: a command
    /// with 17 assigned keystrokes still lays out a remove control inside its
    /// 17th chip, hovering that chip reveals the control, and a real pointer
    /// click at the control's center removes exactly the 17th keystroke.
    #[gpui::test]
    async fn shortcut_chip_pointer_remove_control_beyond_sixteen_keys(
        cx: &mut TestAppContext,
    ) {
        use crate::components::ShortcutCommand;

        // A roomy window so a row that wraps 17 chips fits inside the viewport.
        let window = open_shortcuts_page_roomy(cx);
        let command = ShortcutCommand::SaveDocument;
        let row = shortcut_row_index(command);
        let other_before = draft_shortcut_keys(cx, window, ShortcutCommand::OpenPreferences);
        let defaults = draft_shortcut_keys(cx, window, command);

        // Seventeen distinct, valid keystrokes appended through the production
        // capture helper. The command keeps its resolved defaults and gains one
        // chip per extra key, so the chip at index 16 is the one past the tab
        // registry limit.
        const EXTRA_KEYS: [&str; 15] = [
            "ctrl-alt-a",
            "ctrl-alt-b",
            "ctrl-alt-c",
            "ctrl-alt-d",
            "ctrl-alt-e",
            "ctrl-alt-f",
            "ctrl-alt-g",
            "ctrl-alt-h",
            "ctrl-alt-i",
            "ctrl-alt-j",
            "ctrl-alt-k",
            "ctrl-alt-l",
            "ctrl-alt-m",
            "ctrl-alt-n",
            "ctrl-alt-o",
        ];
        assert_eq!(
            defaults.len() + EXTRA_KEYS.len(),
            17,
            "save-document's platform defaults plus the extra keys should total 17 assigned keystrokes, got {defaults:?}"
        );
        assert!(
            EXTRA_KEYS
                .iter()
                .all(|key| !defaults.iter().any(|default| default == key)),
            "the appended keys {EXTRA_KEYS:?} must be distinct from the platform defaults {defaults:?}"
        );
        window
            .update(cx, |view, _window, cx| {
                for key in EXTRA_KEYS {
                    match append_shortcut_key(&view.keybindings, command, key) {
                        Some(updated) => view.keybindings = updated,
                        None => panic!(
                            "append_shortcut_key rejected the keystroke {key:?}; pick a different test key"
                        ),
                    }
                }
                cx.notify();
            })
            .expect("preferences window should be updateable");
        cx.run_until_parked();
        redraw_preferences(cx, window);

        let mut expected = defaults.clone();
        expected.extend(EXTRA_KEYS.iter().map(|key| key.to_string()));
        // Fail fast: the override must actually resolve to the 17 appended keys,
        // in order, before any rendering or pointer assertion is trusted.
        let keys = draft_shortcut_keys(cx, window, command);
        assert_eq!(
            keys.len(),
            17,
            "the draft override should resolve to exactly 17 assigned keystrokes, got {keys:?} (defaults {defaults:?})"
        );
        assert_eq!(
            keys, expected,
            "the draft override should resolve to the platform defaults followed by the appended keys, in order"
        );

        // Reveal the row and measure the 17th chip directly: the committed
        // `rendered_chip_count` helper caps at the tab registry limit (16), so
        // it cannot count past it.
        let _revealed_row_bounds = reveal_shortcut_row(cx, window, row);
        let row_selector = shortcut_row_selector(row);
        let row_bounds = selector_bounds(cx, window, row_selector)
            .unwrap_or_else(|| panic!("shortcut row {row} ({row_selector}) should be laid out and painted"));

        const BEYOND_LIMIT_INDEX: usize = 16;
        assert!(
            BEYOND_LIMIT_INDEX >= shortcut_remove_tab_limit(),
            "key index {BEYOND_LIMIT_INDEX} should sit past the {}-entry tab registry",
            shortcut_remove_tab_limit()
        );

        let chip_selector = shortcut_chip_selector(row, BEYOND_LIMIT_INDEX);
        let remove_selector = shortcut_remove_selector(row, BEYOND_LIMIT_INDEX);

        // The chip and remove control are laid out even where the row's
        // wrapped chips run past the window's right edge, so measure them
        // without a window-containment assertion first.
        let chip_bounds = selector_bounds(cx, window, chip_selector)
            .unwrap_or_else(|| panic!("the 17th chip {chip_selector} should be laid out and painted"));
        assert!(
            chip_bounds.size.width > px(0.0) && chip_bounds.size.height > px(0.0),
            "the 17th chip {chip_selector} should be laid out with non-zero bounds, got {chip_bounds:?}"
        );
        assert!(
            chip_bounds.left() >= row_bounds.left()
                && chip_bounds.right() <= row_bounds.right()
                && chip_bounds.top() >= row_bounds.top()
                && chip_bounds.bottom() <= row_bounds.bottom(),
            "the 17th chip bounds {chip_bounds:?} should lie inside row bounds {row_bounds:?}"
        );
        let remove_bounds = selector_bounds(cx, window, remove_selector)
            .unwrap_or_else(|| panic!("the 17th chip's remove control {remove_selector} should be laid out and painted"));
        assert!(
            remove_bounds.size.width > px(0.0) && remove_bounds.size.height > px(0.0),
            "the 17th chip's remove control {remove_selector} should be laid out with non-zero bounds, got {remove_bounds:?}"
        );
        assert!(
            remove_bounds.left() >= chip_bounds.left()
                && remove_bounds.right() <= chip_bounds.right()
                && remove_bounds.top() >= chip_bounds.top()
                && remove_bounds.bottom() <= chip_bounds.bottom(),
            "remove control {remove_bounds:?} should lie inside the 17th chip {chip_bounds:?}"
        );
        assert!(
            remove_bounds.left() >= row_bounds.left()
                && remove_bounds.right() <= row_bounds.right()
                && remove_bounds.top() >= row_bounds.top()
                && remove_bounds.bottom() <= row_bounds.bottom(),
            "remove control {remove_bounds:?} should lie inside row bounds {row_bounds:?}"
        );

        // Rows now wrap inside the shortcuts scroll viewport, so the 17th chip
        // is reachable with no horizontal scroll offset at all.
        let window_bounds = preferences_window_bounds(cx, window);
        let chip_bounds =
            visible_selector_bounds(cx, window, window_bounds, chip_selector, "chip");
        let remove_bounds =
            visible_selector_bounds(cx, window, window_bounds, remove_selector, "remove control");
        assert!(
            remove_bounds.left() >= chip_bounds.left()
                && remove_bounds.right() <= chip_bounds.right()
                && remove_bounds.top() >= chip_bounds.top()
                && remove_bounds.bottom() <= chip_bounds.bottom(),
            "remove control {remove_bounds:?} should lie inside the 17th chip {chip_bounds:?}"
        );

        // The control starts hidden/inactive and reveals when the pointer
        // reaches the 17th chip.
        assert_eq!(
            shortcut_chip_hovered(cx, window),
            None,
            "no chip should own hover before the pointer enters one"
        );
        assert!(
            !selector_rendered(cx, window, shortcut_remove_state_selector(true)),
            "no remove control should be clickable before hover"
        );
        {
            let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
            visual.simulate_mouse_move(chip_bounds.center(), None, Modifiers::none());
        }
        redraw_preferences(cx, window);
        assert_eq!(
            shortcut_chip_hovered(cx, window),
            Some((row, BEYOND_LIMIT_INDEX)),
            "hovering chip {chip_selector} at {:?} should make it the hovered chip",
            chip_bounds.center()
        );
        assert!(
            selector_rendered(cx, window, shortcut_remove_state_selector(true)),
            "the 17th chip's remove control should be painted visible/clickable while the chip hovers"
        );

        // Re-query the revealed control and click its center with a real pointer.
        let remove_bounds =
            visible_selector_bounds(cx, window, window_bounds, remove_selector, "remove control");
        {
            let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
            visual.simulate_click(remove_bounds.center(), Modifiers::none());
        }
        redraw_preferences(cx, window);

        let mut after = expected.clone();
        after.remove(BEYOND_LIMIT_INDEX);
        assert_eq!(
            after.len(),
            16,
            "removing the 17th keystroke should leave 16 keys"
        );
        assert_eq!(
            draft_shortcut_keys(cx, window, command),
            after,
            "clicking the 17th chip's remove control should remove only the 17th keystroke, in order"
        );
        assert_eq!(
            draft_shortcut_keys(cx, window, ShortcutCommand::OpenPreferences),
            other_before,
            "removing a key must not touch other commands"
        );
        assert!(
            !selector_rendered(cx, window, shortcut_chip_selector(row, 16)),
            "the removed 17th chip should no longer render"
        );
        assert!(
            !selector_rendered(cx, window, remove_selector),
            "the removed 17th chip's remove control should no longer render"
        );
        assert!(
            selector_rendered(cx, window, shortcut_chip_selector(row, 15)),
            "the 16th chip should still render after removing the 17th keystroke"
        );
        for key_index in 0..after.len() {
            assert!(
                selector_rendered(cx, window, shortcut_chip_selector(row, key_index)),
                "chip {key_index} should still render after removing the 17th keystroke"
            );
        }
    }

    /// Resolves one command's keys against the window's draft config.
    fn draft_shortcut_keys(
        cx: &TestAppContext,
        window: WindowHandle<PreferencesWindow>,
        command: crate::components::ShortcutCommand,
    ) -> Vec<String> {
        window
            .read_with(cx, |view, _| {
                crate::components::resolved_shortcut_keys(&view.keybindings, command)
            })
            .expect("preferences window should be readable")
    }

    /// Row index of `command` inside the categorized shortcuts page, in the
    /// same render order `render_shortcuts_page` uses.
    fn shortcut_row_index(command: crate::components::ShortcutCommand) -> usize {
        use crate::components::ShortcutCategory as Category;
        const CATEGORY_ORDER: [Category; 6] = [
            Category::File,
            Category::Edit,
            Category::Navigation,
            Category::Formatting,
            Category::Block,
            Category::Other,
        ];
        let definitions = crate::components::shortcut_definitions();
        CATEGORY_ORDER
            .iter()
            .flat_map(|category| {
                definitions.iter().filter(move |definition| definition.category == *category)
            })
            .position(|definition| definition.command == command)
            .expect("command is in the shortcut catalog")
    }

    /// Debug-selector id of one rendered keystroke chip.
    ///
    /// The gpui selector registry is keyed by `&'static str`, so the tests
    /// intern the handful of chip selectors they query.
    fn shortcut_chip_selector(row: usize, key_index: usize) -> &'static str {
        let selector = format!("shortcut-chip:{row}:{key_index}");
        Box::leak(selector.into_boxed_str())
    }

    /// Number of chips the shortcuts page rendered for `row`.
    fn rendered_chip_count(
        cx: &mut TestAppContext,
        window: WindowHandle<PreferencesWindow>,
        row: usize,
    ) -> usize {
        (0..shortcut_remove_tab_limit())
            .take_while(|key_index| {
                selector_rendered(cx, window, shortcut_chip_selector(row, *key_index))
            })
            .count()
    }

    #[gpui::test]
    async fn shortcut_chip_basic_record_appends(cx: &mut TestAppContext) {
        use crate::components::ShortcutCommand;

        let window = open_shortcuts_page(cx);
        let command = ShortcutCommand::SaveDocument;
        let row = shortcut_row_index(command);
        let before = draft_shortcut_keys(cx, window, command);
        assert!(
            !before.is_empty(),
            "save-document resolves at least one platform default"
        );
        let other_before = draft_shortcut_keys(cx, window, ShortcutCommand::OpenPreferences);

        for key_index in 0..before.len() {
            assert!(
                selector_rendered(cx, window, shortcut_chip_selector(row, key_index)),
                "key {key_index} should render a chip before recording starts"
            );
        }

        window
            .update(cx, |view, window, cx| {
                view.begin_recording_shortcut(command, &ClickEvent::default(), window, cx)
            })
            .expect("preferences window should be updateable");
        cx.run_until_parked();
        redraw_preferences(cx, window);

        cx.dispatch_keystroke(window.into(), Keystroke::parse("ctrl-alt-s").unwrap());
        cx.run_until_parked();
        redraw_preferences(cx, window);

        let mut expected = before.clone();
        expected.push("ctrl-alt-s".to_string());
        assert_eq!(
            draft_shortcut_keys(cx, window, command),
            expected,
            "recording appends to the resolved keys instead of replacing them"
        );
        assert_eq!(
            draft_shortcut_keys(cx, window, ShortcutCommand::OpenPreferences),
            other_before,
            "recording one command must not touch other commands"
        );
        assert!(
            selector_rendered(cx, window, shortcut_chip_selector(row, before.len())),
            "the appended keystroke should render its own chip"
        );
    }

    #[gpui::test]
    async fn shortcut_chip_basic_one_chip_per_key(cx: &mut TestAppContext) {
        use crate::components::ShortcutCommand;

        let window = open_shortcuts_page(cx);
        let command = ShortcutCommand::SaveDocument;
        let row = shortcut_row_index(command);
        let keys = draft_shortcut_keys(cx, window, command);
        assert!(
            keys.len() > 1,
            "save-document should resolve multiple platform default keys"
        );
        for key_index in 0..keys.len() {
            assert!(
                selector_rendered(cx, window, shortcut_chip_selector(row, key_index)),
                "key {key_index} of {command:?} should render a chip"
            );
        }
        assert!(
            !selector_rendered(cx, window, shortcut_chip_selector(row, keys.len())),
            "no extra chip should render past the resolved keys"
        );
    }

    #[gpui::test]
    async fn shortcut_chip_basic_remove_single_key(cx: &mut TestAppContext) {
        use crate::components::ShortcutCommand;

        let window = open_shortcuts_page(cx);
        let command = ShortcutCommand::SaveDocument;
        let row = shortcut_row_index(command);
        let before = draft_shortcut_keys(cx, window, command);
        assert!(
            before.len() > 1,
            "save-document should resolve multiple platform default keys"
        );
        let other_before = draft_shortcut_keys(cx, window, ShortcutCommand::OpenPreferences);

        let removed = window
            .update(cx, |view, window, cx| {
                view.remove_shortcut_key_at(command, 0, window, cx)
            })
            .expect("preferences window should be updateable");
        assert!(removed, "key index 0 exists and should be removable");
        cx.run_until_parked();
        redraw_preferences(cx, window);

        assert_eq!(
            draft_shortcut_keys(cx, window, command),
            before[1..].to_vec(),
            "removing key 0 leaves the remaining keystrokes in order"
        );
        assert_eq!(
            draft_shortcut_keys(cx, window, ShortcutCommand::OpenPreferences),
            other_before,
            "removing a key must not touch other commands"
        );

        for key_index in 0..before.len() - 1 {
            assert!(
                selector_rendered(cx, window, shortcut_chip_selector(row, key_index)),
                "chip {key_index} should still render after one removal"
            );
        }
        assert_eq!(
            rendered_chip_count(cx, window, row),
            before.len() - 1,
            "the row should render one fewer chip"
        );
    }

    #[gpui::test]
    async fn shortcut_chip_basic_remove_last_key_unbinds(cx: &mut TestAppContext) {
        use crate::components::ShortcutCommand;

        let window = open_shortcuts_page(cx);
        let command = ShortcutCommand::SaveDocument;
        let row = shortcut_row_index(command);
        let mut remaining = draft_shortcut_keys(cx, window, command);
        assert!(
            !remaining.is_empty(),
            "save-document resolves at least one platform default"
        );
        let other_before = draft_shortcut_keys(cx, window, ShortcutCommand::OpenPreferences);

        while !remaining.is_empty() {
            let removed = window
                .update(cx, |view, window, cx| {
                    view.remove_shortcut_key_at(command, 0, window, cx)
                })
                .expect("preferences window should be updateable");
            assert!(removed, "the remaining key should be removable");
            cx.run_until_parked();
            remaining.remove(0);
            assert_eq!(
                draft_shortcut_keys(cx, window, command),
                remaining,
                "each removal leaves exactly the unremoved keys"
            );
        }
        redraw_preferences(cx, window);

        assert!(
            draft_shortcut_keys(cx, window, command).is_empty(),
            "removing the final key leaves the command unbound instead of restoring defaults"
        );
        assert_eq!(
            draft_shortcut_keys(cx, window, ShortcutCommand::OpenPreferences),
            other_before,
            "unbinding one command must not touch other commands"
        );

        assert_eq!(
            rendered_chip_count(cx, window, row),
            0,
            "an unbound row renders zero chips"
        );
        assert!(!selector_rendered(
            cx,
            window,
            shortcut_chip_selector(row, 0)
        ));
    }

    /// Reset on a command restores its defaults while reclaiming only the
    /// conflicting keystrokes from another command's stored override, keeping
    /// that command's unrelated custom keys in order.
    ///
    /// The reclaimed key must also stay owned by the reset command afterwards:
    /// a later removal on it must not resurrect the other command's discarded
    /// keystroke.
    #[test]
    fn shortcut_reset_canonical_reclaims_only_conflicting_keys() {
        use crate::components::{
            normalize_shortcut_config, remove_shortcut_key, reset_shortcut_key,
            resolved_shortcut_keys, shortcut_definitions, ShortcutCommand,
        };

        let target = ShortcutCommand::SaveDocument;
        let other = ShortcutCommand::OpenPreferences;
        let target_defaults = resolved_shortcut_keys(&BTreeMap::new(), target);
        assert!(
            !target_defaults.is_empty(),
            "save-document ships at least one platform default"
        );
        // The reclaimed key must be one another command can hold: same context.
        let definition = shortcut_definitions()
            .iter()
            .find(|definition| definition.command == target)
            .expect("known shortcut command");
        assert!(
            definition.context.is_none(),
            "save-document is a global command"
        );
        let reclaimed = target_defaults[0].clone();

        let other_defaults = resolved_shortcut_keys(&BTreeMap::new(), other);
        assert!(
            !other_defaults.iter().any(|key| *key == reclaimed),
            "the reclaimed key {reclaimed} must not be an open-preferences default"
        );

        let unrelated = "ctrl-alt-shift-k".to_string();
        assert!(
            !other_defaults.contains(&unrelated),
            "the unrelated custom key must not be a default"
        );

        // The target command is explicitly unbound and the other command holds
        // the conflicting key plus an unrelated custom key.
        let mut config = BTreeMap::new();
        config.insert("save_document".to_string(), Vec::new());
        config.insert(
            "open_preferences".to_string(),
            vec![unrelated.clone(), reclaimed.clone()],
        );

        let updated = reset_shortcut_key(&config, target);

        assert_eq!(
            resolved_shortcut_keys(&updated, target),
            target_defaults,
            "reset restores the command's platform defaults"
        );
        assert!(
            !updated.contains_key("save_document"),
            "the reset command's override is dropped: {updated:?}"
        );
        assert_eq!(
            updated.get("open_preferences"),
            Some(&vec![unrelated.clone()]),
            "only the conflicting key is stripped from the other override"
        );
        assert_eq!(
            resolved_shortcut_keys(&updated, other),
            vec![unrelated.clone()],
            "the unrelated custom key survives reset"
        );
        assert_eq!(
            updated,
            normalize_shortcut_config(&updated),
            "the draft returned by reset is canonical"
        );

        // Removing the reclaimed key from the reset command afterwards must not
        // resurrect the other command's previously discarded override key.
        let after_removal = remove_shortcut_key(&updated, target, 0);
        assert_eq!(
            resolved_shortcut_keys(&after_removal, target),
            target_defaults[1..].to_vec(),
            "removing the first key drops exactly that key"
        );
        assert_eq!(
            resolved_shortcut_keys(&after_removal, other),
            vec![unrelated],
            "the discarded conflicting key must not reappear for the other command"
        );
    }

    /// When the other command's only stored key is the reclaimed one, Reset
    /// keeps it as an explicit unbound override instead of leaking the key back
    /// to any other command through defaults.
    #[test]
    fn shortcut_reset_canonical_keeps_explicit_unbind_when_nothing_remains() {
        use crate::components::{
            normalize_shortcut_config, reset_shortcut_key, resolved_shortcut_keys,
            shortcut_definitions, ShortcutCommand,
        };

        let target = ShortcutCommand::SaveDocument;
        let other = ShortcutCommand::OpenPreferences;
        let target_defaults = resolved_shortcut_keys(&BTreeMap::new(), target);
        assert!(
            !target_defaults.is_empty(),
            "save-document ships at least one platform default"
        );
        let reclaimed = target_defaults[0].clone();
        let other_defaults = resolved_shortcut_keys(&BTreeMap::new(), other);
        assert!(
            !other_defaults.iter().any(|key| *key == reclaimed),
            "the reclaimed key {reclaimed} must not be an open-preferences default"
        );

        let mut config = BTreeMap::new();
        config.insert(
            "open_preferences".to_string(),
            vec![reclaimed.clone()],
        );

        let updated = reset_shortcut_key(&config, target);

        assert_eq!(
            updated.get("open_preferences"),
            Some(&Vec::<String>::new()),
            "nothing remains, so the override becomes an explicit unbind: {updated:?}"
        );
        assert!(
            resolved_shortcut_keys(&updated, other).is_empty(),
            "an explicitly unbound command resolves to no keys"
        );
        assert_eq!(
            resolved_shortcut_keys(&updated, target),
            target_defaults,
            "the reset command resolves to its platform defaults"
        );

        let canonical = normalize_shortcut_config(&updated);
        assert_eq!(
            updated, canonical,
            "the draft returned by reset is already canonical"
        );
        assert_eq!(
            canonical.get("open_preferences"),
            Some(&Vec::<String>::new()),
            "canonicalization preserves the explicit empty override"
        );

        // No definition may resolve the reclaimed key to a command other than
        // the one that was reset.
        for definition in shortcut_definitions() {
            if definition.command == target {
                continue;
            }
            assert!(
                !resolved_shortcut_keys(&canonical, definition.command).contains(&reclaimed),
                "{} should not resolve the reclaimed key {reclaimed}",
                definition.id
            );
        }
    }

    /// Reset on a command that has no override is a canonical no-op.
    #[test]
    fn shortcut_reset_canonical_without_override_is_idempotent() {
        use crate::components::{
            normalize_shortcut_config, reset_shortcut_key, resolved_shortcut_keys,
            ShortcutCommand,
        };

        let command = ShortcutCommand::SaveDocument;
        let defaults = resolved_shortcut_keys(&BTreeMap::new(), command);
        let empty = BTreeMap::new();

        let once = reset_shortcut_key(&empty, command);
        assert!(
            once.is_empty(),
            "reset with no overrides keeps a canonical empty draft: {once:?}"
        );
        assert_eq!(
            once,
            normalize_shortcut_config(&once),
            "the default draft stays canonical"
        );
        assert_eq!(
            resolved_shortcut_keys(&once, command),
            defaults,
            "the command resolves to its platform defaults"
        );

        let twice = reset_shortcut_key(&once, command);
        assert_eq!(
            twice, once,
            "resetting again produces the same canonical draft"
        );
    }

    #[gpui::test]
    async fn shortcut_chip_basic_reset_restores_defaults(cx: &mut TestAppContext) {
        use crate::components::ShortcutCommand;

        let window = open_shortcuts_page(cx);
        let command = ShortcutCommand::SaveDocument;
        let row = shortcut_row_index(command);
        let defaults = draft_shortcut_keys(cx, window, command);
        assert!(
            !defaults.is_empty(),
            "save-document resolves at least one platform default"
        );

        window
            .update(cx, |view, window, cx| {
                view.remove_shortcut_key_at(command, 0, window, cx)
            })
            .expect("preferences window should be updateable");
        cx.run_until_parked();
        assert_ne!(
            draft_shortcut_keys(cx, window, command),
            defaults,
            "removing a key should change the draft config"
        );

        window
            .update(cx, |view, window, cx| {
                view.reset_shortcut(command, &ClickEvent::default(), window, cx)
            })
            .expect("preferences window should be updateable");
        cx.run_until_parked();
        redraw_preferences(cx, window);

        assert_eq!(
            draft_shortcut_keys(cx, window, command),
            defaults,
            "reset should restore the platform default keys"
        );

        for key_index in 0..defaults.len() {
            assert!(
                selector_rendered(cx, window, shortcut_chip_selector(row, key_index)),
                "reset should re-render chip {key_index}"
            );
        }
    }

    /// Appends `extra_keys` to `command`'s resolved keys through the production
    /// capture helper, writes the updated bindings through the entity and
    /// notifies, then returns the expected ordered key list.
    fn shortcut_chip_viewport_append_keys(
        cx: &mut TestAppContext,
        window: WindowHandle<PreferencesWindow>,
        command: crate::components::ShortcutCommand,
        extra_keys: &[&str],
    ) -> Vec<String> {
        let defaults = draft_shortcut_keys(cx, window, command);
        assert!(
            extra_keys
                .iter()
                .all(|key| !defaults.iter().any(|default| default == key)),
            "the appended keys {extra_keys:?} must be distinct from the platform defaults {defaults:?}"
        );
        window
            .update(cx, |view, _window, cx| {
                for key in extra_keys {
                    match append_shortcut_key(&view.keybindings, command, key) {
                        Some(updated) => view.keybindings = updated,
                        None => panic!(
                            "append_shortcut_key rejected the keystroke {key:?}; pick a different test key"
                        ),
                    }
                }
                cx.notify();
            })
            .expect("preferences window should be updateable");
        cx.run_until_parked();
        redraw_preferences(cx, window);
        let mut expected = defaults;
        expected.extend(extra_keys.iter().map(|key| key.to_string()));
        assert_eq!(
            draft_shortcut_keys(cx, window, command),
            expected,
            "the draft override should resolve to the platform defaults followed by the appended keys, in order"
        );
        expected
    }

    /// Every painted child of a shortcut row - the command label, every chip
    /// and its keystroke label, the Record button and the Reset button - stays
    /// inside the shortcuts scroll viewport at the production 720x480 window
    /// size, even for a row that has accumulated 17 keystrokes and must wrap.
    #[gpui::test]
    async fn shortcut_chip_viewport_rows_fit_painted_viewport_width(cx: &mut TestAppContext) {
        use crate::components::ShortcutCommand;

        let window = open_shortcuts_page(cx);
        let command = ShortcutCommand::SaveDocument;
        let row = shortcut_row_index(command);

        const EXTRA_KEYS: [&str; 15] = [
            "ctrl-alt-a",
            "ctrl-alt-b",
            "ctrl-alt-c",
            "ctrl-alt-d",
            "ctrl-alt-e",
            "ctrl-alt-f",
            "ctrl-alt-g",
            "ctrl-alt-h",
            "ctrl-alt-i",
            "ctrl-alt-j",
            "ctrl-alt-k",
            "ctrl-alt-l",
            "ctrl-alt-m",
            "ctrl-alt-n",
            "ctrl-alt-o",
        ];
        let expected = shortcut_chip_viewport_append_keys(cx, window, command, &EXTRA_KEYS);
        assert_eq!(
            expected.len(),
            17,
            "save-document should resolve to 17 assigned keystrokes, got {expected:?}"
        );

        let _revealed_row_bounds = reveal_shortcut_row(cx, window, row);
        let viewport = shortcuts_viewport_bounds(cx, window);
        let window_bounds = preferences_window_bounds(cx, window);
        assert!(
            viewport.left() >= window_bounds.left() && viewport.right() <= window_bounds.right(),
            "the shortcuts scroll viewport {viewport:?} should lie inside the window bounds {window_bounds:?}"
        );

        let row_bounds = selector_bounds(cx, window, shortcut_row_selector(row))
            .unwrap_or_else(|| panic!("shortcut row {row} should be laid out and painted"));
        assert!(
            row_bounds.left() >= viewport.left() && row_bounds.right() <= viewport.right(),
            "shortcut row {row} bounds {row_bounds:?} should lie inside the scroll viewport {viewport:?}"
        );

        let label_selector = shortcut_command_label_selector(row);
        let label_bounds = selector_bounds(cx, window, label_selector)
            .unwrap_or_else(|| panic!("command label {label_selector} should be painted"));
        assert!(
            label_bounds.left() >= viewport.left() && label_bounds.right() <= viewport.right(),
            "command label {label_selector} bounds {label_bounds:?} should lie inside the scroll viewport {viewport:?}"
        );

        for key_index in 0..expected.len() {
            let chip_selector = shortcut_chip_selector(row, key_index);
            let chip_bounds = selector_bounds(cx, window, chip_selector)
                .unwrap_or_else(|| panic!("chip {chip_selector} should be laid out and painted"));
            assert!(
                chip_bounds.left() >= viewport.left() && chip_bounds.right() <= viewport.right(),
                "chip {chip_selector} bounds {chip_bounds:?} should lie inside the scroll viewport {viewport:?}"
            );
            let chip_label_selector = shortcut_label_selector(row, key_index);
            let chip_label_bounds = selector_bounds(cx, window, chip_label_selector)
                .unwrap_or_else(|| panic!("chip label {chip_label_selector} should be painted"));
            assert!(
                chip_label_bounds.left() >= viewport.left()
                    && chip_label_bounds.right() <= viewport.right(),
                "chip label {chip_label_selector} bounds {chip_label_bounds:?} should lie inside the scroll viewport {viewport:?}"
            );
        }

        for (selector, subject) in [
            (shortcut_record_button_selector(row), "Record button"),
            (shortcut_reset_button_selector(row), "Reset button"),
        ] {
            let button_bounds = selector_bounds(cx, window, selector)
                .unwrap_or_else(|| panic!("{subject} {selector} should be laid out and painted"));
            assert!(
                button_bounds.left() >= viewport.left()
                    && button_bounds.right() <= viewport.right(),
                "{subject} {selector} bounds {button_bounds:?} should lie inside the scroll viewport {viewport:?}"
            );
        }
    }

    /// A late chip - index 16 of a row carrying 17 keystrokes - is reachable at
    /// 720x480 with no horizontal scroll offset at all: hovering its painted
    /// center reveals its remove control and a real pointer click there removes
    /// exactly that keystroke.
    #[gpui::test]
    async fn shortcut_chip_viewport_late_chip_pointer_without_horizontal_offset(
        cx: &mut TestAppContext,
    ) {
        use crate::components::ShortcutCommand;

        let window = open_shortcuts_page(cx);
        let command = ShortcutCommand::SaveDocument;
        let row = shortcut_row_index(command);
        let other_before = draft_shortcut_keys(cx, window, ShortcutCommand::OpenPreferences);

        const EXTRA_KEYS: [&str; 15] = [
            "ctrl-alt-a",
            "ctrl-alt-b",
            "ctrl-alt-c",
            "ctrl-alt-d",
            "ctrl-alt-e",
            "ctrl-alt-f",
            "ctrl-alt-g",
            "ctrl-alt-h",
            "ctrl-alt-i",
            "ctrl-alt-j",
            "ctrl-alt-k",
            "ctrl-alt-l",
            "ctrl-alt-m",
            "ctrl-alt-n",
            "ctrl-alt-o",
        ];
        let expected = shortcut_chip_viewport_append_keys(cx, window, command, &EXTRA_KEYS);
        assert_eq!(
            expected.len(),
            17,
            "save-document should resolve to 17 assigned keystrokes, got {expected:?}"
        );

        let _revealed_row_bounds = reveal_shortcut_row(cx, window, row);
        let window_bounds = preferences_window_bounds(cx, window);
        let viewport = shortcuts_viewport_bounds(cx, window);

        // The page is never scrolled horizontally: the offset stays at zero and
        // this test never writes scroll x directly.
        let offset_before = window
            .read_with(cx, |view, _| {
                view.page_scroll_handle(shortcuts_scroll_viewport_selector())
                    .offset()
            })
            .expect("preferences window should be readable");
        assert_eq!(
            offset_before.x,
            px(0.0),
            "the shortcuts page must not be scrolled horizontally, got {offset_before:?}"
        );

        const LATE_CHIP_INDEX: usize = 16;
        let chip_selector = shortcut_chip_selector(row, LATE_CHIP_INDEX);
        // The late chip must already fit inside the scroll viewport's width, so
        // no horizontal scroll offset is needed to reach it.
        let chip_bounds = selector_bounds(cx, window, chip_selector)
            .unwrap_or_else(|| panic!("late chip {chip_selector} should be laid out and painted"));
        assert!(
            chip_bounds.left() >= viewport.left() && chip_bounds.right() <= viewport.right(),
            "late chip {chip_selector} bounds {chip_bounds:?} should lie inside the scroll viewport {viewport:?}"
        );
        // Bring the late chip into the fold with the page's own scroll handle,
        // touching only its vertical offset: scroll x is never written directly.
        let chip_in_view = shortcut_chip_viewport_scroll_to_chip(cx, window, chip_selector);
        assert_eq!(
            window
                .read_with(cx, |view, _| view
                    .page_scroll_handle(shortcuts_scroll_viewport_selector())
                    .offset()
                    .x)
                .expect("preferences window should be readable"),
            px(0.0),
            "reaching the late chip must not need a horizontal scroll offset"
        );
        let chip_bounds =
            visible_selector_bounds(cx, window, window_bounds, chip_selector, "chip");
        assert!(
            chip_in_view.left() >= viewport.left() && chip_in_view.right() <= viewport.right(),
            "late chip {chip_selector} bounds {chip_in_view:?} should lie inside the scroll viewport {viewport:?}"
        );

        // The control starts hidden/inactive and reveals when the pointer
        // reaches the late chip.
        assert_eq!(
            shortcut_chip_hovered(cx, window),
            None,
            "no chip should own hover before the pointer enters one"
        );
        assert!(
            !selector_rendered(cx, window, shortcut_remove_state_selector(true)),
            "no remove control should be clickable before hover"
        );
        {
            let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
            visual.simulate_mouse_move(chip_bounds.center(), None, Modifiers::none());
        }
        redraw_preferences(cx, window);
        assert_eq!(
            shortcut_chip_hovered(cx, window),
            Some((row, LATE_CHIP_INDEX)),
            "hovering chip {chip_selector} at {:?} should make it the hovered chip",
            chip_bounds.center()
        );
        assert!(
            selector_rendered(cx, window, shortcut_remove_state_selector(true)),
            "the 17th chip's remove control should be painted visible/clickable while the chip hovers"
        );

        // Re-query the revealed control and click its center with a real pointer.
        let remove_selector = shortcut_remove_selector(row, LATE_CHIP_INDEX);
        let remove_bounds =
            visible_selector_bounds(cx, window, window_bounds, remove_selector, "remove control");
        {
            let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
            visual.simulate_click(remove_bounds.center(), Modifiers::none());
        }
        redraw_preferences(cx, window);

        let mut after = expected.clone();
        after.remove(LATE_CHIP_INDEX);
        assert_eq!(
            after.len(),
            16,
            "removing the 17th keystroke should leave 16 keys"
        );
        assert_eq!(
            draft_shortcut_keys(cx, window, command),
            after,
            "clicking the late chip's remove control should remove only that keystroke, in order"
        );
        assert_eq!(
            draft_shortcut_keys(cx, window, ShortcutCommand::OpenPreferences),
            other_before,
            "removing a key must not touch other commands"
        );
        assert!(
            !selector_rendered(cx, window, chip_selector),
            "the removed late chip should no longer render"
        );
        assert!(
            !selector_rendered(cx, window, remove_selector),
            "the removed late chip's remove control should no longer render"
        );
        for key_index in 0..after.len() {
            assert!(
                selector_rendered(cx, window, shortcut_chip_selector(row, key_index)),
                "chip {key_index} should still render after removing the late keystroke"
            );
        }
    }

    /// Clicks a painted button with a real pointer move + click at its center.
    ///
    /// The pre-move mirrors a real pointer landing on the control before the
    /// click, so hover-driven controls reveal before they are pressed.
    fn click_visible_selector(
        cx: &mut TestAppContext,
        window: WindowHandle<PreferencesWindow>,
        window_bounds: Bounds<Pixels>,
        selector: &'static str,
        subject: &str,
    ) {
        let bounds = visible_selector_bounds(cx, window, window_bounds, selector, subject);
        {
            let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
            visual.simulate_mouse_move(bounds.center(), None, Modifiers::none());
        }
        redraw_preferences(cx, window);
        {
            let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
            visual.simulate_click(bounds.center(), Modifiers::none());
        }
        cx.run_until_parked();
        redraw_preferences(cx, window);
    }

    /// The reported Reset scenario, driven end to end through the view's draft
    /// and its production handlers: Copy is unbound, Cut then records Copy's
    /// platform default keystroke plus one unrelated custom key, and Reset on
    /// Copy must reclaim only the conflicting key.
    ///
    /// A later removal on Copy must not resurrect Cut's discarded override.
    #[gpui::test]
    async fn shortcut_rowfix_reset_reclaims_only_conflicting_keys(cx: &mut TestAppContext) {
        use crate::components::{
            ShortcutCommand, normalize_shortcut_config, resolved_shortcut_keys,
            shortcut_definitions,
        };

        let window = open_shortcuts_page(cx);
        let copy = ShortcutCommand::Copy;
        let cut = ShortcutCommand::Cut;
        let copy_row = shortcut_row_index(copy);
        let copy_defaults = draft_shortcut_keys(cx, window, copy);
        let cut_defaults = draft_shortcut_keys(cx, window, cut);
        assert!(
            !copy_defaults.is_empty(),
            "copy should resolve at least one platform default keystroke"
        );
        let copy_definition = shortcut_definitions()
            .iter()
            .find(|definition| definition.command == copy)
            .expect("copy has a shortcut definition");
        let cut_definition = shortcut_definitions()
            .iter()
            .find(|definition| definition.command == cut)
            .expect("cut has a shortcut definition");
        assert_eq!(
            copy_definition.context, cut_definition.context,
            "copy and cut share a context so their keystrokes can conflict"
        );
        assert!(
            !cut_defaults.iter().any(|key| copy_defaults.contains(key)),
            "cut must not ship a copy default keystroke: copy {copy_defaults:?} cut {cut_defaults:?}"
        );

        // Make Copy unbound by removing every one of its keystrokes through the
        // production removal handler, then redraw.
        let _ = reveal_shortcut_row(cx, window, copy_row);
        for _ in 0..copy_defaults.len() {
            let removed = window
                .update(cx, |view, window, cx| {
                    view.remove_shortcut_key_at(copy, 0, window, cx)
                })
                .expect("preferences window should be updateable");
            assert!(removed, "each copy default keystroke should be removable");
            cx.run_until_parked();
        }
        redraw_preferences(cx, window);
        assert!(
            draft_shortcut_keys(cx, window, copy).is_empty(),
            "removing every copy keystroke must leave copy unbound"
        );

        // Record the conflicting key for Cut through the production record path,
        // then add one unrelated custom key to Cut through the same path.
        let cut_row = shortcut_row_index(cut);
        let _cut_row_bounds = reveal_shortcut_row(cx, window, cut_row);
        window
            .update(cx, |view, window, cx| {
                view.begin_recording_shortcut(cut, &ClickEvent::default(), window, cx)
            })
            .expect("preferences window should be updateable");
        cx.run_until_parked();
        redraw_preferences(cx, window);
        cx.dispatch_keystroke(
            window.into(),
            Keystroke::parse(&copy_defaults[0]).expect("copy default keystroke should parse"),
        );
        cx.run_until_parked();
        redraw_preferences(cx, window);

        const UNRELATED_KEY: &str = "ctrl-shift-f13";
        assert!(
            !cut_defaults.iter().any(|key| key == UNRELATED_KEY),
            "the unrelated custom key {UNRELATED_KEY} must not be a cut default"
        );
        assert!(
            copy_defaults[0] != UNRELATED_KEY,
            "the unrelated custom key {UNRELATED_KEY} must not be the recorded copy default"
        );
        window
            .update(cx, |view, window, cx| {
                view.begin_recording_shortcut(cut, &ClickEvent::default(), window, cx)
            })
            .expect("preferences window should be updateable");
        cx.run_until_parked();
        redraw_preferences(cx, window);
        cx.dispatch_keystroke(
            window.into(),
            Keystroke::parse(UNRELATED_KEY).expect("unrelated custom keystroke should parse"),
        );
        cx.run_until_parked();
        redraw_preferences(cx, window);

        // At this point Cut holds its own defaults plus the recorded conflicting
        // key and the unrelated custom key, in that order.
        let mut cut_expected = cut_defaults.clone();
        cut_expected.push(copy_defaults[0].clone());
        cut_expected.push(UNRELATED_KEY.to_string());
        assert_eq!(
            draft_shortcut_keys(cx, window, cut),
            cut_expected,
            "cut should resolve to its defaults plus the conflicting key and the unrelated custom key in order"
        );
        let cut_override_before = window
            .read_with(cx, |view, _| view.keybindings.clone())
            .expect("preferences window should be readable")
            .get(cut_definition.id)
            .cloned()
            .expect("cut should store a draft override");
        assert!(
            cut_override_before.contains(&copy_defaults[0])
                && cut_override_before.contains(&UNRELATED_KEY.to_string()),
            "cut's stored override should hold both the conflicting and the unrelated key: {cut_override_before:?}"
        );

        // Reset Copy through the production click path (a real pointer click on
        // the row's Reset button).
        let window_bounds = preferences_window_bounds(cx, window);
        let copy_reset_selector = shortcut_reset_button_selector(copy_row);
        click_visible_selector(cx, window, window_bounds, copy_reset_selector, "reset button");

        assert_eq!(
            draft_shortcut_keys(cx, window, copy),
            copy_defaults,
            "reset restores copy's platform defaults"
        );
        let draft = window
            .read_with(cx, |view, _| view.keybindings.clone())
            .expect("preferences window should be readable");
        let cut_override_after = draft
            .get(cut_definition.id)
            .cloned()
            .expect("cut should keep its draft override after copy's reset");
        assert!(
            !cut_override_after.contains(&copy_defaults[0]),
            "the reclaimed keystroke {} must be stripped from cut's override: {cut_override_after:?}",
            copy_defaults[0]
        );
        assert_eq!(
            cut_override_after,
            cut_override_before
                .iter()
                .filter(|key| **key != copy_defaults[0])
                .cloned()
                .collect::<Vec<_>>(),
            "cut's override should keep its own keys in order with only the reclaimed key removed: {draft:?}"
        );
        let cut_after_reset = draft_shortcut_keys(cx, window, cut);
        assert!(
            !cut_after_reset.contains(&copy_defaults[0]),
            "cut must not resolve to the reclaimed keystroke: {cut_after_reset:?}"
        );
        assert_eq!(
            cut_after_reset,
            cut_override_after,
            "cut should resolve to its surviving override keys"
        );
        let normalized = normalize_shortcut_config(&draft);
        assert_eq!(
            normalized, draft,
            "reset leaves a canonical draft with no conflicting pairs"
        );
        for (index, left) in shortcut_definitions().iter().enumerate() {
            let left_keys = resolved_shortcut_keys(&normalized, left.command);
            for right in shortcut_definitions().iter().skip(index + 1) {
                if left.context != right.context {
                    continue;
                }
                let right_keys = resolved_shortcut_keys(&normalized, right.command);
                assert!(
                    !left_keys.iter().any(|key| right_keys.contains(key)),
                    "{} and {} must not share a keystroke after reset: {left_keys:?} {right_keys:?}",
                    left.id,
                    right.id
                );
            }
        }

        // Removing Copy's first key again must not resurrect Cut's discarded
        // conflicting key.
        let _copy_row_bounds = reveal_shortcut_row(cx, window, copy_row);
        window
            .update(cx, |view, window, cx| {
                view.remove_shortcut_key_at(copy, 0, window, cx)
            })
            .expect("preferences window should be updateable");
        cx.run_until_parked();
        redraw_preferences(cx, window);

        assert_eq!(
            draft_shortcut_keys(cx, window, copy),
            copy_defaults[1..].to_vec(),
            "removing the first copy key drops exactly that key"
        );
        let after_removal = window
            .read_with(cx, |view, _| view.keybindings.clone())
            .expect("preferences window should be readable");
        let cut_override_final = after_removal
            .get(cut_definition.id)
            .cloned()
            .expect("cut should still store its draft override");
        assert_eq!(
            cut_override_final, cut_override_after,
            "cut's override must stay unchanged after copy loses a key: {after_removal:?}"
        );
        assert!(
            !cut_override_final.contains(&copy_defaults[0]),
            "the discarded conflicting keystroke must not reappear for cut: {cut_override_final:?}"
        );
    }

    /// Removing the only hovered chip clears the stored hover index, and a chip
    /// recreated by Reset stays hidden until the pointer actually reaches it.
    #[gpui::test]
    async fn shortcut_rowfix_hover_cleared_when_chip_removed(cx: &mut TestAppContext) {
        use crate::components::ShortcutCommand;

        let window = open_shortcuts_page_roomy(cx);
        let command = ShortcutCommand::SaveDocument;
        let row = shortcut_row_index(command);
        let defaults = draft_shortcut_keys(cx, window, command);
        assert!(
            defaults.len() > 1,
            "save-document should resolve multiple platform default keys"
        );

        // Drive the row down to a single remaining key through the production
        // removal path.
        let _row_bounds = reveal_shortcut_row(cx, window, row);
        while draft_shortcut_keys(cx, window, command).len() > 1 {
            let removed = window
                .update(cx, |view, window, cx| {
                    view.remove_shortcut_key_at(command, 1, window, cx)
                })
                .expect("preferences window should be updateable");
            assert!(removed, "the trailing key should be removable");
            cx.run_until_parked();
        }
        redraw_preferences(cx, window);
        assert_eq!(
            draft_shortcut_keys(cx, window, command),
            vec![defaults[0].clone()],
            "the row should now resolve to a single key"
        );
        assert_eq!(
            rendered_chip_count(cx, window, row),
            1,
            "the row should render exactly one chip"
        );

        let _row_bounds = reveal_shortcut_row(cx, window, row);
        hover_chip_and_click_remove(cx, window, row, 0);

        assert!(
            draft_shortcut_keys(cx, window, command).is_empty(),
            "removing the last chip leaves the command unbound"
        );
        assert_eq!(
            rendered_chip_count(cx, window, row),
            0,
            "an unbound row renders zero chips"
        );
        assert!(
            !selector_rendered(cx, window, shortcut_chip_selector(row, 0)),
            "no chip should render after removing the last one"
        );
        assert_eq!(
            shortcut_chip_hovered(cx, window),
            None,
            "removing the hovered chip must clear the stored hovered-chip index"
        );

        // Click Reset through the real pointer path without ever moving the
        // pointer back over a chip: the pointer goes to the Reset button.
        let window_bounds = preferences_window_bounds(cx, window);
        let reset_selector = shortcut_reset_button_selector(row);
        click_visible_selector(cx, window, window_bounds, reset_selector, "reset button");

        assert_eq!(
            draft_shortcut_keys(cx, window, command),
            defaults,
            "reset restores the command's platform default keys"
        );
        let _row_bounds = reveal_shortcut_row(cx, window, row);
        assert!(
            selector_rendered(cx, window, shortcut_chip_selector(row, 0)),
            "reset should re-render the default chip at index 0"
        );
        assert_eq!(
            shortcut_chip_hovered(cx, window),
            None,
            "the pointer is on the Reset button, so no chip owns hover"
        );
        assert!(
            selector_rendered(cx, window, shortcut_remove_state_selector(false)),
            "the restored remove control should paint hidden/inactive while unhovered"
        );
        assert!(
            !selector_rendered(cx, window, shortcut_remove_state_selector(true)),
            "the restored remove control must not be clickable until the chip is hovered"
        );

        // Moving the pointer onto the restored chip reveals its remove control.
        let window_bounds = preferences_window_bounds(cx, window);
        let chip_selector = shortcut_chip_selector(row, 0);
        let chip_bounds = visible_selector_bounds(cx, window, window_bounds, chip_selector, "chip");
        {
            let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
            visual.simulate_mouse_move(chip_bounds.center(), None, Modifiers::none());
        }
        redraw_preferences(cx, window);
        assert_eq!(
            shortcut_chip_hovered(cx, window),
            Some((row, 0)),
            "hovering the restored chip should make it the hovered chip"
        );
        assert!(
            selector_rendered(cx, window, shortcut_remove_state_selector(true)),
            "the restored remove control should become visible/clickable on hover"
        );
    }

    /// A pointer removal on a mid-list row hands keyboard focus to a surviving
    /// control of that same row, and Tab/Shift-Tab keep moving within it instead
    /// of jumping to the page's first shortcut control.
    #[gpui::test]
    async fn shortcut_rowfix_remove_focus_continues_from_row(cx: &mut TestAppContext) {
        use crate::components::ShortcutCommand;

        let window = open_shortcuts_page_roomy(cx);
        let command = ShortcutCommand::BoldSelection;
        let row = shortcut_row_index(command);
        assert!(
            row > 0,
            "the targeted row {row} should sit below the page's first shortcut row"
        );
        let before = draft_shortcut_keys(cx, window, command);
        assert!(
            before.len() > 1,
            "the targeted command should resolve multiple platform default keys"
        );

        // Walking focus into the page and onto a later stop mirrors a keyboard
        // user who then clicks a remove control; the first stop the page owns is
        // shortcut row 0, so walk on until focus has left that control.
        for _ in 0..64 {
            let focused = focused_stop_key(cx, window);
            if focused
                .as_deref()
                .is_some_and(|key| key.starts_with("prefs-tab-shortcut-") && key != "prefs-tab-shortcut-0-record")
            {
                break;
            }
            cx.dispatch_keystroke(window.into(), Keystroke::parse("tab").unwrap());
            cx.run_until_parked();
            redraw_preferences(cx, window);
        }

        let _row_bounds = reveal_shortcut_row(cx, window, row);
        let before_focus = focused_stop_key(cx, window);
        assert!(
            before_focus
                .as_deref()
                .is_some_and(|key| key.starts_with("prefs-tab-shortcut-")
                    && !key.contains("-remove-")),
            "a shortcut tab stop should hold focus before the removal, got {before_focus:?}"
        );
        assert_ne!(
            before_focus.as_deref(),
            Some("prefs-tab-shortcut-0-record"),
            "focus should not already sit on the page's first shortcut control"
        );

        hover_chip_and_click_remove(cx, window, row, 0);
        assert_eq!(
            draft_shortcut_keys(cx, window, command),
            before[1..].to_vec(),
            "clicking the revealed remove control removes key index 0 in order"
        );

        let record_key = format!("prefs-tab-shortcut-{row}-record");
        let reset_key = format!("prefs-tab-shortcut-{row}-reset");
        let first_key = "prefs-tab-shortcut-0-record";
        assert_eq!(
            focused_stop_key(cx, window).as_deref(),
            Some(record_key.as_str()),
            "removal should move focus to the same row's surviving Record tab stop"
        );
        assert!(
            !focused_stop_key(cx, window)
                .as_deref()
                .is_some_and(|key| key.contains("-remove-")),
            "focus must never stay on a removed chip's remove control"
        );
        assert_ne!(
            focused_stop_key(cx, window).as_deref(),
            Some(first_key),
            "focus must not jump to the page's first shortcut control"
        );

        // Tab advances within the same row, to its Reset tab stop.
        cx.dispatch_keystroke(window.into(), Keystroke::parse("tab").unwrap());
        cx.run_until_parked();
        redraw_preferences(cx, window);
        assert_eq!(
            focused_stop_key(cx, window).as_deref(),
            Some(reset_key.as_str()),
            "tab should land on the same row's Reset tab stop"
        );

        // Shift-Tab returns within the same row, never to the first shortcut
        // control.
        cx.dispatch_keystroke(window.into(), Keystroke::parse("shift-tab").unwrap());
        cx.run_until_parked();
        redraw_preferences(cx, window);
        assert_eq!(
            focused_stop_key(cx, window).as_deref(),
            Some(record_key.as_str()),
            "shift-tab should stay in the same row"
        );
        assert_ne!(
            focused_stop_key(cx, window).as_deref(),
            Some(first_key),
            "shift-tab must never jump to the page's first shortcut control"
        );
    }

    /// End-to-end regression for an *explicitly unbound* command.
    ///
    /// Removing the last key of a command stores an explicit empty override.
    /// That override must survive saving to `config.toml`, reloading, and
    /// re-installing key bindings: the former default keystroke must stop
    /// resolving to the action while every other command keeps its bindings.
    #[gpui::test]
    async fn shortcut_unbound_save_install_removes_and_stays_unbound(
        cx: &mut TestAppContext,
    ) {
        use crate::components::{
            ShortcutCommand, default_primary_shortcut_key, install_keybindings,
            resolved_keybindings, resolved_shortcut_keys,
        };

        init_preferences_test_app(cx);

        let root = std::env::temp_dir().join(format!(
            "velotype-preferences-shortcut-unbound-save-install-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).expect("temp root should exist");
        let dirs = VelotypeConfigDirs::from_root(&root);

        // Start from a clean keymap with the platform defaults installed so
        // SaveDocument has a working shortcut for the positive control.
        cx.update(|cx| {
            cx.clear_key_bindings();
            install_keybindings(cx, &BTreeMap::new());
        });

        let command = ShortcutCommand::SaveDocument;
        let former_key = default_primary_shortcut_key(command)
            .expect("save-document ships a default keystroke");
        let default_keys = resolved_shortcut_keys(&BTreeMap::new(), command);
        assert!(
            default_keys.contains(&former_key),
            "the primary default keystroke should be part of the resolved defaults: {default_keys:?}"
        );

        // Positive control: under defaults the former key resolves to the
        // SaveDocument action through the live keymap, with no redraw needed.
        assert!(
            keystroke_dispatches_save_document(cx, &former_key),
            "defaults must bind {former_key} to the SaveDocument action"
        );
        assert!(
            resolved_keybindings(&BTreeMap::new())
                .iter()
                .any(binds_save_document),
            "the SaveDocument predicate must detect the default bindings"
        );

        let other_before = resolved_shortcut_keys(&BTreeMap::new(), ShortcutCommand::OpenPreferences);
        assert!(
            !other_before.is_empty(),
            "open-preferences resolves at least one platform default"
        );

        // Remove every default key for SaveDocument through the committed
        // key-model helper, which stores an explicit empty override.
        let mut draft = BTreeMap::new();
        for _ in 0..default_keys.len() {
            draft = super::remove_shortcut_key(&draft, command, 0);
        }
        assert_eq!(
            draft.get("save_document"),
            Some(&Vec::<String>::new()),
            "removing every key stores an explicit empty override"
        );

        // Save that draft through the real preferences save path.
        let mut preferences = AppPreferences::default();
        preferences.keybindings = draft;
        save_app_preferences_with_dirs(&preferences, &dirs)
            .expect("unbound shortcut preferences should save");

        let saved_text =
            std::fs::read_to_string(dirs.app_config_file()).expect("config.toml should exist");
        assert!(
            saved_text.contains("save_document = []"),
            "the explicit unbind must be persisted: {saved_text}"
        );

        // Reload from the file with the existing load path.
        let reloaded = read_app_preferences_with_dirs(&dirs).expect("preferences should reload");
        assert_eq!(
            reloaded.keybindings.get("save_document"),
            Some(&Vec::new()),
            "the reloaded keybindings must contain the explicit empty override"
        );
        assert!(
            resolved_shortcut_keys(&reloaded.keybindings, command).is_empty(),
            "an explicitly unbound command must resolve to no keys, not defaults"
        );
        assert_eq!(
            resolved_shortcut_keys(&reloaded.keybindings, ShortcutCommand::OpenPreferences),
            other_before,
            "unbinding SaveDocument must not disturb another command's keys"
        );

        // Apply the reloaded preferences the way the production apply path does.
        cx.update(|cx| {
            cx.clear_key_bindings();
            install_keybindings(cx, &reloaded.keybindings);
        });

        assert!(
            !resolved_keybindings(&reloaded.keybindings)
                .iter()
                .any(binds_save_document),
            "no binding may map to the SaveDocument action once it is unbound"
        );
        assert!(
            !keystroke_dispatches_save_document(cx, &former_key),
            "the former default keystroke {former_key} must no longer dispatch SaveDocument"
        );

        // Another command's bindings stayed intact in the live keymap too.
        for key in &other_before {
            assert!(
                keystroke_dispatches_open_preferences(cx, key),
                "{key} should still dispatch OpenPreferences after the reload"
            );
        }

        let _ = std::fs::remove_dir_all(root);
    }

    /// Reads the command currently armed for key capture.
    fn armed_recording_command(
        cx: &TestAppContext,
        window: WindowHandle<PreferencesWindow>,
    ) -> Option<crate::components::ShortcutCommand> {
        window
            .read_with(cx, |view, _| view.recording_shortcut)
            .expect("preferences window should be readable")
    }

    /// Reads the current shortcut validation error, if any.
    fn shortcut_error_message(
        cx: &TestAppContext,
        window: WindowHandle<PreferencesWindow>,
    ) -> Option<String> {
        window
            .read_with(cx, |view, _| view.shortcut_error.clone())
            .expect("preferences window should be readable")
    }

    /// The localized English label for a shortcut command.
    fn english_shortcut_command_label(command: crate::components::ShortcutCommand) -> String {
        let strings = crate::i18n::I18nStrings::en_us();
        PreferencesWindow::shortcut_command_label(command, &strings)
    }

    /// Arms `command` for recording through the production Record click handler
    /// (a real pointer hover + click on the row's Record button).
    fn arm_record_by_click(
        cx: &mut TestAppContext,
        window: WindowHandle<PreferencesWindow>,
        command: crate::components::ShortcutCommand,
        row: usize,
    ) {
        let window_bounds = preferences_window_bounds(cx, window);
        let selector = shortcut_record_button_selector(row);
        click_visible_selector(cx, window, window_bounds, selector, "record button");
        assert_eq!(
            armed_recording_command(cx, window),
            Some(command),
            "clicking the row's Record button should arm recording for {command:?}"
        );
    }

    /// A Reset on a *different* command must end the armed recording state
    /// everywhere, so the next valid keystroke does not silently bind to the
    /// command that was being recorded.
    #[gpui::test]
    async fn shortcut_gate2_reset_clears_other_command_recording(cx: &mut TestAppContext) {
        use crate::components::ShortcutCommand;

        let window = open_shortcuts_page(cx);
        let a = ShortcutCommand::SaveDocument;
        let b = ShortcutCommand::OpenPreferences;
        let a_row = shortcut_row_index(a);
        let b_row = shortcut_row_index(b);
        let a_keys_before = draft_shortcut_keys(cx, window, a);
        let b_keys_before = draft_shortcut_keys(cx, window, b);

        let _a_row_bounds = reveal_shortcut_row(cx, window, a_row);
        arm_record_by_click(cx, window, a, a_row);

        // Reset a different command (B) through the production handler.
        let _b_row_bounds = reveal_shortcut_row(cx, window, b_row);
        window
            .update(cx, |view, window, cx| {
                view.reset_shortcut(b, &ClickEvent::default(), window, cx)
            })
            .expect("preferences window should be updateable");
        cx.run_until_parked();
        redraw_preferences(cx, window);

        assert_eq!(
            armed_recording_command(cx, window),
            None,
            "reset on another command must clear the armed recording state"
        );

        // A valid, non-conflicting keystroke must no longer be captured.
        const NEXT_KEY: &str = "ctrl-alt-z";
        assert!(
            !a_keys_before.iter().any(|key| key == NEXT_KEY)
                && !b_keys_before.iter().any(|key| key == NEXT_KEY),
            "the test keystroke {NEXT_KEY} must not already be bound"
        );
        cx.dispatch_keystroke(window.into(), Keystroke::parse(NEXT_KEY).unwrap());
        cx.run_until_parked();
        redraw_preferences(cx, window);

        assert_eq!(
            draft_shortcut_keys(cx, window, a),
            a_keys_before,
            "after the cross-command reset, {NEXT_KEY} must not be appended to the previously armed command"
        );
        assert_eq!(
            draft_shortcut_keys(cx, window, b),
            b_keys_before,
            "the reset command keeps its own defaults"
        );
        assert_eq!(
            shortcut_error_message(cx, window),
            None,
            "the stray keystroke must not surface a shortcut validation error"
        );
    }

    /// While a row is armed for recording, its existing chips and their remove
    /// controls stay rendered and laid out, and a real pointer click on a
    /// revealed remove control still removes exactly that keystroke.
    #[gpui::test]
    async fn shortcut_gate2_recording_keeps_and_removes_chips(cx: &mut TestAppContext) {
        use crate::components::ShortcutCommand;

        let window = open_shortcuts_page(cx);
        let command = ShortcutCommand::SaveDocument;
        let row = shortcut_row_index(command);
        let before = draft_shortcut_keys(cx, window, command);
        assert!(
            before.len() > 1,
            "save-document should resolve multiple platform default keys"
        );
        let other_before = draft_shortcut_keys(cx, window, ShortcutCommand::OpenPreferences);

        let _row_bounds = reveal_shortcut_row(cx, window, row);
        arm_record_by_click(cx, window, command, row);
        redraw_preferences(cx, window);

        // Every existing chip and its remove control stays rendered and laid out
        // with non-zero bounds inside the row's horizontal extent while recording.
        let window_bounds = preferences_window_bounds(cx, window);
        let row_bounds = shortcut_row_bounds(cx, window, row, window_bounds);
        for key_index in 0..before.len() {
            let chip_selector = shortcut_chip_selector(row, key_index);
            let chip_bounds = selector_bounds(cx, window, chip_selector)
                .unwrap_or_else(|| panic!("chip {chip_selector} should be laid out while recording"));
            assert!(
                chip_bounds.size.width > px(0.0) && chip_bounds.size.height > px(0.0),
                "chip {chip_selector} bounds {chip_bounds:?} should be non-zero while recording"
            );
            assert!(
                chip_bounds.left() >= row_bounds.left() && chip_bounds.right() <= row_bounds.right(),
                "chip {chip_selector} bounds {chip_bounds:?} should stay inside the row {row_bounds:?}"
            );
            let remove_selector = shortcut_remove_selector(row, key_index);
            let remove_bounds = selector_bounds(cx, window, remove_selector).unwrap_or_else(|| {
                panic!("remove control {remove_selector} should be laid out while recording")
            });
            assert!(
                remove_bounds.size.width > px(0.0) && remove_bounds.size.height > px(0.0),
                "remove control {remove_selector} bounds {remove_bounds:?} should be non-zero while recording"
            );
            assert!(
                remove_bounds.left() >= row_bounds.left()
                    && remove_bounds.right() <= row_bounds.right(),
                "remove control {remove_selector} bounds {remove_bounds:?} should stay inside the row {row_bounds:?}"
            );
        }
        assert_eq!(
            rendered_chip_count(cx, window, row),
            before.len(),
            "arming recording must not add an addressable chip for the prompt slot"
        );
        assert!(
            !selector_rendered(cx, window, shortcut_chip_selector(row, before.len())),
            "the recording prompt chip carries no chip id, so the next index is not rendered"
        );

        // Hover chip 0 and click its revealed remove control with a real pointer.
        let chip_selector = shortcut_chip_selector(row, 0);
        let chip_bounds = visible_selector_bounds(cx, window, window_bounds, chip_selector, "chip");
        {
            let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
            visual.simulate_mouse_move(chip_bounds.center(), None, Modifiers::none());
        }
        redraw_preferences(cx, window);
        assert_eq!(
            shortcut_chip_hovered(cx, window),
            Some((row, 0)),
            "hovering chip {chip_selector} while recording should still reveal it"
        );
        assert!(
            selector_rendered(cx, window, shortcut_remove_state_selector(true)),
            "the hovered chip's remove control should paint clickable while recording"
        );
        assert!(
            armed_recording_command(cx, window) == Some(command),
            "hovering a chip must not disarm recording"
        );

        let remove_selector = shortcut_remove_selector(row, 0);
        let remove_bounds =
            visible_selector_bounds(cx, window, window_bounds, remove_selector, "remove control");
        {
            let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
            visual.simulate_click(remove_bounds.center(), Modifiers::none());
        }
        cx.run_until_parked();
        redraw_preferences(cx, window);

        assert_eq!(
            draft_shortcut_keys(cx, window, command),
            before[1..].to_vec(),
            "a pointer click on the revealed remove control removes exactly key 0 while recording"
        );
        assert_eq!(
            draft_shortcut_keys(cx, window, ShortcutCommand::OpenPreferences),
            other_before,
            "removing a key while recording must not touch other commands"
        );
    }

    /// Reset activated by keyboard while the pointer rests over *another* row's
    /// chip must clear the stored hover index, so that other row's chip renders
    /// its remove control hidden/inactive until the pointer actually hovers it.
    #[gpui::test]
    async fn shortcut_gate2_reset_clears_hover_in_other_row(cx: &mut TestAppContext) {
        use crate::components::ShortcutCommand;

        let window = open_shortcuts_page(cx);
        let copy = ShortcutCommand::Copy;
        let cut = ShortcutCommand::Cut;
        let copy_row = shortcut_row_index(copy);
        let cut_row = shortcut_row_index(cut);
        let copy_defaults = draft_shortcut_keys(cx, window, copy);
        let cut_defaults = draft_shortcut_keys(cx, window, cut);
        assert!(
            !copy_defaults.is_empty(),
            "copy should resolve at least one platform default keystroke"
        );
        assert!(
            !cut_defaults.iter().any(|key| copy_defaults.contains(key)),
            "cut must not ship a copy default keystroke: copy {copy_defaults:?} cut {cut_defaults:?}"
        );

        // Unbind Copy through the production removal handler.
        let _ = reveal_shortcut_row(cx, window, copy_row);
        for _ in 0..copy_defaults.len() {
            let removed = window
                .update(cx, |view, window, cx| {
                    view.remove_shortcut_key_at(copy, 0, window, cx)
                })
                .expect("preferences window should be updateable");
            assert!(removed, "each copy default keystroke should be removable");
            cx.run_until_parked();
        }
        redraw_preferences(cx, window);
        assert!(
            draft_shortcut_keys(cx, window, copy).is_empty(),
            "removing every copy keystroke must leave copy unbound"
        );

        // Record Copy's key (plus a shorter key) on Cut through the production
        // record path. Cut keeps its own defaults first, so the reassigned key
        // lands on the trailing chip index.
        let _cut_row_bounds = reveal_shortcut_row(cx, window, cut_row);
        let reassigned_key = copy_defaults[0].clone();
        let shorter_key = if reassigned_key == "ctrl-alt-f13" {
            "ctrl-alt-f14"
        } else {
            "ctrl-alt-f13"
        };
        for key in [reassigned_key.as_str(), shorter_key] {
            window
                .update(cx, |view, window, cx| {
                    view.begin_recording_shortcut(cut, &ClickEvent::default(), window, cx)
                })
                .expect("preferences window should be updateable");
            cx.run_until_parked();
            redraw_preferences(cx, window);
            cx.dispatch_keystroke(
                window.into(),
                Keystroke::parse(key).expect("recorded keystroke should parse"),
            );
            cx.run_until_parked();
            redraw_preferences(cx, window);
        }
        let cut_expected: Vec<String> = cut_defaults
            .iter()
            .cloned()
            .chain([reassigned_key.clone(), shorter_key.to_string()])
            .collect();
        assert_eq!(
            draft_shortcut_keys(cx, window, cut),
            cut_expected,
            "cut should resolve to its defaults plus the reassigned key and a shorter key, in order"
        );
        let reassigned_index = cut_expected
            .iter()
            .position(|key| *key == reassigned_key)
            .expect("the reassigned key should be in cut's resolved keys");

        // Reveal Copy's row, then Tab to focus Copy's Reset button.
        let _copy_row_bounds = reveal_shortcut_row(cx, window, copy_row);
        window
            .update(cx, |view, window, cx| {
                view.focus_clicked_tab(&format!("prefs-tab-shortcut-{copy_row}-reset"), window, cx)
            })
            .expect("preferences window should be updateable");
        redraw_preferences(cx, window);
        assert_eq!(
            focused_stop_key(cx, window).as_deref(),
            Some(format!("prefs-tab-shortcut-{copy_row}-reset").as_str()),
            "focus should sit on Copy's Reset button"
        );

        // Hover Cut's reassigned chip with a real pointer move: it must reveal.
        let _cut_row_bounds_again = reveal_shortcut_row(cx, window, cut_row);
        let window_bounds = preferences_window_bounds(cx, window);
        let cut_chip_selector = shortcut_chip_selector(cut_row, reassigned_index);
        let cut_chip_bounds =
            visible_selector_bounds(cx, window, window_bounds, cut_chip_selector, "chip");
        {
            let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
            visual.simulate_mouse_move(cut_chip_bounds.center(), None, Modifiers::none());
        }
        redraw_preferences(cx, window);
        assert_eq!(
            shortcut_chip_hovered(cx, window),
            Some((cut_row, reassigned_index)),
            "hovering Cut's reassigned chip should make it the hovered chip"
        );
        assert!(
            selector_rendered(cx, window, shortcut_remove_state_selector(true)),
            "Cut's hovered chip should reveal its remove control"
        );

        // Re-focus Copy's Reset button (revealing Cut's row may have moved focus),
        // then activate it with a real Enter keystroke and no pointer move.
        window
            .update(cx, |view, window, cx| {
                view.focus_clicked_tab(&format!("prefs-tab-shortcut-{copy_row}-reset"), window, cx)
            })
            .expect("preferences window should be updateable");
        redraw_preferences(cx, window);
        cx.dispatch_keystroke(window.into(), Keystroke::parse("enter").unwrap());
        cx.run_until_parked();
        redraw_preferences(cx, window);

        assert_eq!(
            draft_shortcut_keys(cx, window, copy),
            copy_defaults,
            "keyboard-activated Reset should restore copy's platform defaults"
        );
        assert_eq!(
            shortcut_chip_hovered(cx, window),
            None,
            "Reset must clear the stored hover index even when the pointer is over another row's chip"
        );

        // Cut's chip at the affected index still has laid-out bounds but its
        // remove control must render hidden/inactive until the pointer reaches it.
        let _cut_row_bounds_after = reveal_shortcut_row(cx, window, cut_row);
        let cut_chips_after = draft_shortcut_keys(cx, window, cut);
        assert!(
            cut_chips_after.len() > reassigned_index,
            "cut should still resolve a chip at the affected index: {cut_chips_after:?}"
        );
        let cut_chip_bounds_after = selector_bounds(cx, window, cut_chip_selector)
            .unwrap_or_else(|| panic!("chip {cut_chip_selector} should still be laid out"));
        assert!(
            cut_chip_bounds_after.size.width > px(0.0) && cut_chip_bounds_after.size.height > px(0.0),
            "chip {cut_chip_selector} bounds {cut_chip_bounds_after:?} should be non-zero"
        );
        assert!(
            selector_rendered(cx, window, shortcut_remove_state_selector(false)),
            "Cut's chip remove control should paint hidden/inactive after the cross-row reset"
        );
        assert!(
            !selector_rendered(cx, window, shortcut_remove_state_selector(true)),
            "no chip's remove control should stay clickable without a live hover"
        );

        // Moving the pointer onto the chip again reveals it.
        {
            let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
            visual.simulate_mouse_move(cut_chip_bounds_after.center(), None, Modifiers::none());
        }
        redraw_preferences(cx, window);
        assert_eq!(
            shortcut_chip_hovered(cx, window),
            Some((cut_row, reassigned_index)),
            "the replacement chip should reveal once the pointer actually hovers it"
        );
        assert!(
            selector_rendered(cx, window, shortcut_remove_state_selector(true)),
            "the hovered replacement chip's remove control should paint clickable again"
        );
    }

    /// A no-op Reset (a command already at its platform defaults) must not drop
    /// the live hover on an unchanged chip in another row: the chip keeps its
    /// remove control revealed and clickable, so a real pointer click on that
    /// control still removes exactly key index 0 with no pointer re-entry.
    #[gpui::test]
    async fn shortcut_reset_hover_noop_keeps_unchanged_chip_usable(cx: &mut TestAppContext) {
        use crate::components::ShortcutCommand;

        let window = open_shortcuts_page_roomy(cx);
        let a = ShortcutCommand::SaveDocument;
        let b = ShortcutCommand::Copy;
        let a_row = shortcut_row_index(a);
        let b_row = shortcut_row_index(b);
        assert_ne!(a_row, b_row, "reset and hovered rows must be distinct rows");

        // A must already sit at its platform defaults so Reset is a no-op on
        // the draft; B resolves normally with at least one chip to hover.
        let a_defaults = draft_shortcut_keys(cx, window, a);
        let b_before = draft_shortcut_keys(cx, window, b);
        assert!(
            !b_before.is_empty(),
            "copy should resolve at least one platform default keystroke"
        );

        // Reveal B's row and hover chip index 0 with a real pointer move.
        let _b_row_bounds = reveal_shortcut_row(cx, window, b_row);
        let window_bounds = preferences_window_bounds(cx, window);
        let b_chip_selector = shortcut_chip_selector(b_row, 0);
        let b_chip_bounds =
            visible_selector_bounds(cx, window, window_bounds, b_chip_selector, "chip");
        {
            let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
            visual.simulate_mouse_move(b_chip_bounds.center(), None, Modifiers::none());
        }
        redraw_preferences(cx, window);
        assert_eq!(
            shortcut_chip_hovered(cx, window),
            Some((b_row, 0)),
            "hovering chip {b_chip_selector} at {:?} should make it the hovered chip",
            b_chip_bounds.center()
        );
        assert!(
            selector_rendered(cx, window, shortcut_remove_state_selector(true)),
            "B's hovered chip should reveal its remove control"
        );

        // Focus A's Reset button through the production focus path, without
        // moving the pointer off B's chip.
        let reset_key = format!("prefs-tab-shortcut-{a_row}-reset");
        window
            .update(cx, |view, window, cx| {
                view.focus_clicked_tab(&reset_key, window, cx)
            })
            .expect("preferences window should be updateable");
        redraw_preferences(cx, window);
        assert_eq!(
            focused_stop_key(cx, window).as_deref(),
            Some(reset_key.as_str()),
            "focus should sit on A's Reset button"
        );

        // Activate Reset with a real Enter keystroke (keyboard activation).
        cx.dispatch_keystroke(window.into(), Keystroke::parse("enter").unwrap());
        cx.run_until_parked();
        redraw_preferences(cx, window);

        assert_eq!(
            draft_shortcut_keys(cx, window, a),
            a_defaults,
            "Reset on a defaults command should leave its draft keys unchanged"
        );
        assert_eq!(
            draft_shortcut_keys(cx, window, b),
            b_before,
            "a no-op Reset in another row must not touch B's draft keys"
        );
        assert_eq!(
            shortcut_chip_hovered(cx, window),
            Some((b_row, 0)),
            "a no-op Reset must preserve the live hover on the unchanged chip in another row"
        );
        assert!(
            selector_rendered(cx, window, shortcut_remove_state_selector(true)),
            "the unchanged hovered chip's remove control must still paint clickable"
        );

        // B's chip is still on-screen, and its remove control is clickable.
        let b_chip_bounds_after =
            visible_selector_bounds(cx, window, window_bounds, b_chip_selector, "chip");
        let b_remove_selector = shortcut_remove_selector(b_row, 0);
        let b_remove_bounds = visible_selector_bounds(
            cx,
            window,
            window_bounds,
            b_remove_selector,
            "remove control",
        );
        assert!(
            b_remove_bounds.left() >= b_chip_bounds_after.left()
                && b_remove_bounds.right() <= b_chip_bounds_after.right()
                && b_remove_bounds.top() >= b_chip_bounds_after.top()
                && b_remove_bounds.bottom() <= b_chip_bounds_after.bottom(),
            "remove control {b_remove_bounds:?} should lie inside chip {b_chip_bounds_after:?}"
        );

        // Remove key 0 with a REAL pointer click at the remove control's center,
        // with no pointer leave/re-enter to re-arm hover.
        {
            let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
            visual.simulate_mouse_down(
                b_remove_bounds.center(),
                gpui::MouseButton::Left,
                Modifiers::none(),
            );
            visual.simulate_mouse_up(
                b_remove_bounds.center(),
                gpui::MouseButton::Left,
                Modifiers::none(),
            );
        }
        redraw_preferences(cx, window);

        assert_eq!(
            draft_shortcut_keys(cx, window, b),
            b_before[1..].to_vec(),
            "clicking the revealed remove control removes exactly key index 0 in order"
        );
        assert_eq!(
            draft_shortcut_keys(cx, window, a),
            a_defaults,
            "removing B's key must not touch A's keys"
        );
    }

    /// When Reset changes another row's resolved keys so its chips relayout out
    /// from under the resting pointer, the stored hover must be dropped: the
    /// replacement chip's remove control renders hidden/inactive, with extra
    /// chips potentially wrapped onto another line, until the pointer actually
    /// moves onto the new chip bounds.
    #[gpui::test]
    async fn shortcut_reset_hover_replaced_chip_hides_until_hover(cx: &mut TestAppContext) {
        use crate::components::ShortcutCommand;

        let window = open_shortcuts_page(cx);
        let reset_command = ShortcutCommand::Copy;
        let hovered_command = ShortcutCommand::Cut;
        let reset_row = shortcut_row_index(reset_command);
        let hovered_row = shortcut_row_index(hovered_command);
        let hovered_defaults = draft_shortcut_keys(cx, window, hovered_command);
        assert!(
            !hovered_defaults.is_empty(),
            "cut should resolve at least one platform default keystroke"
        );

        // Unbind the reset command through the production removal handler, then
        // record one of its default keystrokes on the hovered row. Reset (which
        // reclaims conflicting keys from other commands) will then change the
        // hovered row's resolved key list and relayout its chips.
        let reset_defaults = draft_shortcut_keys(cx, window, reset_command);
        let tail_key = reset_defaults[0].clone();
        let _ = reveal_shortcut_row(cx, window, reset_row);
        for _ in 0..reset_defaults.len() {
            let removed = window
                .update(cx, |view, window, cx| {
                    view.remove_shortcut_key_at(reset_command, 0, window, cx)
                })
                .expect("preferences window should be updateable");
            assert!(removed, "each default keystroke should be removable");
            cx.run_until_parked();
        }
        redraw_preferences(cx, window);
        assert!(
            draft_shortcut_keys(cx, window, reset_command).is_empty(),
            "removing every default keystroke should leave the reset command unbound"
        );

        let _ = reveal_shortcut_row(cx, window, hovered_row);
        window
            .update(cx, |view, window, cx| {
                view.begin_recording_shortcut(hovered_command, &ClickEvent::default(), window, cx)
            })
            .expect("preferences window should be updateable");
        cx.run_until_parked();
        redraw_preferences(cx, window);
        cx.dispatch_keystroke(
            window.into(),
            Keystroke::parse(tail_key.as_str()).expect("the tail keystroke should parse"),
        );
        cx.run_until_parked();
        redraw_preferences(cx, window);
        let hovered_with_tail = draft_shortcut_keys(cx, window, hovered_command);
        assert_eq!(
            hovered_with_tail.len(),
            hovered_defaults.len() + 1,
            "recording the tail key should append one keystroke to the hovered row"
        );

        // Hover the tail chip - the one whose keystroke Reset reclaims - with a
        // real pointer move.
        let _ = reveal_shortcut_row(cx, window, hovered_row);
        let window_bounds = preferences_window_bounds(cx, window);
        let hovered_key_index = hovered_with_tail
            .iter()
            .position(|key| *key == tail_key)
            .expect("the tail keystroke should be resolved on the hovered row");
        let before_chip_selector = shortcut_chip_selector(hovered_row, hovered_key_index);
        let before_chip_bounds =
            visible_selector_bounds(cx, window, window_bounds, before_chip_selector, "chip");
        let hover_point = gpui::point(
            before_chip_bounds.right() - px(2.0),
            before_chip_bounds.center().y,
        );
        {
            let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
            visual.simulate_mouse_move(hover_point, None, Modifiers::none());
        }
        redraw_preferences(cx, window);
        assert_eq!(
            shortcut_chip_hovered(cx, window),
            Some((hovered_row, hovered_key_index)),
            "hovering chip {before_chip_selector} should make it the hovered chip"
        );
        assert!(
            selector_rendered(cx, window, shortcut_remove_state_selector(true)),
            "the hovered chip should reveal its remove control"
        );

        // Reset the OTHER row: it reclaims the hovered row's conflicting tail
        // keystroke, so the hovered row's resolved key list changes and the chip
        // under the resting pointer is replaced.
        window
            .update(cx, |view, window, cx| {
                view.reset_shortcut(reset_command, &ClickEvent::default(), window, cx)
            })
            .expect("preferences window should be updateable");
        cx.run_until_parked();
        redraw_preferences(cx, window);
        assert_eq!(
            draft_shortcut_keys(cx, window, reset_command),
            reset_defaults,
            "Reset should restore the reset command's platform defaults"
        );
        let hovered_after = draft_shortcut_keys(cx, window, hovered_command);
        assert_ne!(
            hovered_after, hovered_with_tail,
            "Reset should have changed the hovered row's resolved keys"
        );

        // The pointer still rests where the reclaimed chip was; that chip is
        // gone. The stored hover must never keep naming the replaced chip, and
        // the remove control may only render clickable for a chip whose rendered
        // bounds actually contain the pointer.
        let resting = hover_point;
        let resting_chip = (0..hovered_after.len()).find(|key_index| {
            selector_bounds(cx, window, shortcut_chip_selector(hovered_row, *key_index))
                .is_some_and(|bounds| bounds.contains(&resting))
        });
        match shortcut_chip_hovered(cx, window) {
            None => {
                assert!(
                    selector_rendered(cx, window, shortcut_remove_state_selector(false)),
                    "no live hover should leave every remove control hidden/inactive"
                );
                assert!(
                    !selector_rendered(cx, window, shortcut_remove_state_selector(true)),
                    "no remove control should be clickable without a live hover"
                );
            },
            Some((row, key_index)) => {
                assert_eq!(
                    (row, key_index),
                    (hovered_row, resting_chip.unwrap_or(usize::MAX)),
                    "the stored hover must name the chip that is actually under the pointer"
                );
                assert!(
                    resting_chip.is_some(),
                    "the stored hover must only be set for a chip the pointer is inside"
                );
            },
        }

        // Moving the pointer onto the surviving chip at the hovered index
        // reveals it again.
        let surviving_index = hovered_after.len() - 1;
        let after_chip_selector = shortcut_chip_selector(hovered_row, surviving_index);
        let after_chip_bounds =
            visible_selector_bounds(cx, window, window_bounds, after_chip_selector, "chip");
        {
            let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
            visual.simulate_mouse_move(after_chip_bounds.center(), None, Modifiers::none());
        }
        redraw_preferences(cx, window);
        assert_eq!(
            shortcut_chip_hovered(cx, window),
            Some((hovered_row, surviving_index)),
            "the chip should reveal once the pointer actually hovers it"
        );
        assert!(
            selector_rendered(cx, window, shortcut_remove_state_selector(true)),
            "the hovered chip's remove control should paint clickable again"
        );
    }

    /// At the production 720x480 window the longest localized shortcut label is
    /// painted fully inside the scroll viewport, separated by a positive gap
    /// from the chips column and the action buttons, and is not ellipsized to a
    /// single line.
    #[gpui::test]
    async fn shortcut_gate2_long_label_wraps_at_production_width(cx: &mut TestAppContext) {
        use crate::components::{ShortcutCommand, ShortcutCategory, shortcut_definitions};

        let window = open_shortcuts_page(cx);

        // Derive the longest built-in label by scanning the catalog, in the same
        // render order `render_shortcuts_page` uses.
        const CATEGORY_ORDER: [ShortcutCategory; 6] = [
            ShortcutCategory::File,
            ShortcutCategory::Edit,
            ShortcutCategory::Navigation,
            ShortcutCategory::Formatting,
            ShortcutCategory::Block,
            ShortcutCategory::Other,
        ];
        let definitions = shortcut_definitions();
        let ordered: Vec<ShortcutCommand> = CATEGORY_ORDER
            .iter()
            .flat_map(|category| {
                definitions
                    .iter()
                    .filter(move |definition| definition.category == *category)
            })
            .map(|definition| definition.command)
            .collect();
        let (row, command, label) = ordered
            .iter()
            .enumerate()
            .map(|(row, command)| {
                (
                    row,
                    *command,
                    english_shortcut_command_label(*command),
                )
            })
            .max_by_key(|(_, _, label)| label.chars().count())
            .expect("the shortcut catalog should not be empty");
        assert!(
            !label.is_empty(),
            "the longest built-in label should be a non-empty string"
        );
        assert!(
            label.chars().count() >= 12,
            "the longest built-in label should be a long name, got {label:?}"
        );
        assert_eq!(
            shortcut_row_index(command),
            row,
            "the scanned longest-label row index should match the rendered row order"
        );

        let _row_bounds = reveal_shortcut_row(cx, window, row);
        let viewport = shortcuts_viewport_bounds(cx, window);

        let label_selector = shortcut_command_label_selector(row);
        let label_bounds = selector_bounds(cx, window, label_selector)
            .unwrap_or_else(|| panic!("command label {label_selector} should be painted"));
        assert!(
            label_bounds.left() >= viewport.left() && label_bounds.right() <= viewport.right(),
            "command label {label_selector} bounds {label_bounds:?} should lie inside the scroll viewport {viewport:?}"
        );

        // The chips column starts where the first chip begins; the action buttons
        // start where the Record button begins. The label must sit a positive gap
        // to the left of both.
        let first_chip_bounds = selector_bounds(cx, window, shortcut_chip_selector(row, 0))
            .unwrap_or_else(|| panic!("the longest-label row should paint its first chip"));
        let record_selector = shortcut_record_button_selector(row);
        let record_bounds = selector_bounds(cx, window, record_selector)
            .unwrap_or_else(|| panic!("Record button {record_selector} should be painted"));
        assert!(
            label_bounds.right() + px(1.0) <= first_chip_bounds.left(),
            "command label right edge {:?} should sit a positive gap before the chips column left edge {:?}",
            label_bounds.right(),
            first_chip_bounds.left()
        );
        assert!(
            label_bounds.right() + px(1.0) <= record_bounds.left(),
            "command label right edge {:?} should sit a positive gap before the Record button {:?} left edge {:?}",
            label_bounds.right(),
            record_selector,
            record_bounds.left()
        );

        // The label is not squashed to one ellipsized line. A wrapped label paints
        // taller than a single body line; a truncated single line would paint one
        // line tall. Derive the single-line advance from the theme body text size
        // (the label's own text size): either the painted height exceeds one line
        // (wrapped), or the painted width reaches at least the single-line advance
        // of the full label (which cannot fit a 180px column unless wrapped).
        let body_font_size = cx.update(|cx| {
            cx.try_global::<ThemeManager>()
                .map(|manager| manager.current().typography.dialog_body_size)
                .unwrap_or(13.0)
        });
        let single_line_height = px(body_font_size * 1.5);
        let single_line_advance = px(body_font_size * 0.55 * label.chars().count() as f32);
        assert!(
            label_bounds.size.height > single_line_height
                || label_bounds.size.width >= single_line_advance,
            "the longest built-in label {label:?} painted {label_bounds:?} should wrap beyond a single line (single line height {single_line_height:?}) or span a full single-line advance {single_line_advance:?}, not ellipsize"
        );

        // The full label string is present in the row: the label element carries
        // the full name and is painted (not dropped to a truncated prefix).
        assert!(
            selector_rendered(cx, window, label_selector),
            "the longest built-in label element should be rendered"
        );
        assert!(
            label.chars().count() >= 24,
            "the longest built-in label should be a long command name, got {label:?}"
        );

        // The widest-label row's chips and buttons all stay inside the viewport.
        let keys = draft_shortcut_keys(cx, window, command);
        for key_index in 0..keys.len() {
            let chip_selector = shortcut_chip_selector(row, key_index);
            let chip_bounds = selector_bounds(cx, window, chip_selector)
                .unwrap_or_else(|| panic!("chip {chip_selector} should be laid out and painted"));
            assert!(
                chip_bounds.left() >= viewport.left() && chip_bounds.right() <= viewport.right(),
                "chip {chip_selector} bounds {chip_bounds:?} should lie inside the scroll viewport {viewport:?}"
            );
            let remove_selector = shortcut_remove_selector(row, key_index);
            let remove_bounds = selector_bounds(cx, window, remove_selector).unwrap_or_else(|| {
                panic!("remove control {remove_selector} should be laid out and painted")
            });
            assert!(
                remove_bounds.left() >= viewport.left()
                    && remove_bounds.right() <= viewport.right(),
                "remove control {remove_selector} bounds {remove_bounds:?} should lie inside the scroll viewport {viewport:?}"
            );
        }
        for (selector, subject) in [
            (record_selector, "Record button"),
            (shortcut_reset_button_selector(row), "Reset button"),
        ] {
            let button_bounds = selector_bounds(cx, window, selector)
                .unwrap_or_else(|| panic!("{subject} {selector} should be laid out and painted"));
            assert!(
                button_bounds.left() >= viewport.left() && button_bounds.right() <= viewport.right(),
                "{subject} {selector} bounds {button_bounds:?} should lie inside the scroll viewport {viewport:?}"
            );
        }
    }

    /// Records `key` for `command` through the production record path, without
    /// touching the pointer: arms recording (which opens the command's row,
    /// possibly scrolled away) and dispatches the keystroke through the window.
    fn record_shortcut_key_without_pointer(
        cx: &mut TestAppContext,
        window: WindowHandle<PreferencesWindow>,
        command: crate::components::ShortcutCommand,
        key: &str,
    ) {
        let row = shortcut_row_index(command);
        let _ = reveal_shortcut_row(cx, window, row);
        window
            .update(cx, |view, window, cx| {
                view.begin_recording_shortcut(command, &ClickEvent::default(), window, cx)
            })
            .expect("preferences window should be updateable");
        cx.run_until_parked();
        redraw_preferences(cx, window);
        cx.dispatch_keystroke(
            window.into(),
            Keystroke::parse(key).expect("recorded keystroke should parse"),
        );
        cx.run_until_parked();
        redraw_preferences(cx, window);
    }

    /// The rendered order of the shortcuts page is the raw catalog order grouped
    /// by category, so a raw index can name a different command than the row at
    /// that index. Capturing a keystroke for such a raw-index-colliding command
    /// renders in a row below the hovered one, which leaves the hovered chip (and
    /// its revealed remove control) untouched: the chip keeps its hover, and a
    /// real pointer click on the remove control still removes exactly that key.
    #[gpui::test]
    async fn shortcut_capture_hover_unchanged_chip_survives_capture(cx: &mut TestAppContext) {
        let window = open_shortcuts_page_roomy(cx);

        // Derive the raw-index collision from the production catalog order
        // helpers: find the first raw catalog entry whose command renders at a
        // lower rendered row than its raw index.
        let raw = crate::components::shortcut_definitions();
        let ordered = PreferencesWindow::ordered_shortcut_definitions();
        let (hovered_row, colliding_row) = raw
            .iter()
            .enumerate()
            .find_map(|(raw_index, definition)| {
                let rendered_row = ordered
                    .iter()
                    .position(|ordered_definition| {
                        ordered_definition.command == definition.command
                    })
                    .expect("every raw command is rendered");
                (raw_index > rendered_row).then_some((rendered_row, raw_index))
            })
            .expect("the catalog should contain a raw-index-colliding command");
        let hovered_command = ordered[hovered_row].command;
        let colliding_command = ordered[colliding_row].command;
        assert_ne!(
            hovered_command, colliding_command,
            "the raw-index collision should resolve two distinct commands"
        );
        assert_eq!(
            shortcut_row_index(colliding_command),
            colliding_row,
            "the colliding command should render at its rendered row"
        );
        assert_eq!(
            shortcut_row_index(hovered_command),
            hovered_row,
            "the hovered command should render at its rendered row"
        );
        assert!(
            colliding_row > hovered_row,
            "the colliding command should render in a row below the hovered row"
        );
        // Skip raw commands that resolve no keys, since there is nothing to
        // append to (the record path would only store an override for them).
        let colliding_before = draft_shortcut_keys(cx, window, colliding_command);
        assert!(
            !colliding_before.is_empty(),
            "the colliding command should resolve at least one platform default"
        );

        // Hover a fully visible chip on the hovered row with a real pointer move.
        //
        // Arming recording for the colliding command reveals its row, which
        // scrolls the shortcuts page; at the roomy window size both rows fit
        // inside the page viewport together, so the hovered chip stays inside
        // the window and under the resting pointer. Only choose a hovered row
        // pair that has that property.
        let hovered_key_count = draft_shortcut_keys(cx, window, hovered_command).len();
        assert!(
            hovered_key_count > 0,
            "the hovered row's command should resolve at least one keystroke"
        );
        // `reveal_shortcut_row` scrolls just enough to bring a row into the page
        // viewport, so the pair is chosen such that revealing the colliding row
        // (as arming recording does) and then the hovered row leaves the chip in
        // place and both rows visible together; otherwise the hovered chip would
        // scroll out from under the resting pointer and the hover would
        // legitimately change.
        let mut pair_choice = None;
        for candidate_row in 0..colliding_row {
            let candidate_command = ordered[candidate_row].command;
            let candidate_keys = draft_shortcut_keys(cx, window, candidate_command);
            if candidate_keys.is_empty() {
                continue;
            }
            let _ = reveal_shortcut_row(cx, window, candidate_row);
            let window_bounds = preferences_window_bounds(cx, window);
            let Some(row_bounds) =
                selector_bounds(cx, window, shortcut_row_selector(candidate_row))
            else {
                continue;
            };
            if row_bounds.top() < window_bounds.top()
                || row_bounds.bottom() > window_bounds.bottom()
            {
                continue;
            }
            // Reveal the colliding row first, then the candidate row, and check
            // the colliding row is still fully inside the window afterwards.
            let _ = reveal_shortcut_row(cx, window, colliding_row);
            let colliding_inside = selector_bounds(
                cx,
                window,
                shortcut_row_selector(colliding_row),
            )
            .is_some_and(|bounds| {
                bounds.top() >= window_bounds.top() && bounds.bottom() <= window_bounds.bottom()
            });
            if !colliding_inside {
                continue;
            }
            for key_index in 0..candidate_keys.len() {
                let selector = shortcut_chip_selector(candidate_row, key_index);
                let Some(chip_bounds) = selector_bounds(cx, window, selector) else {
                    continue;
                };
                // The chip must sit fully inside the window, inside the page
                // viewport, and clear of its edges so no scrolling is needed and
                // the resting pointer never lands on a neighbor row.
                let viewport = shortcuts_viewport_bounds(cx, window);
                if chip_bounds.left() < window_bounds.left()
                    || chip_bounds.right() > window_bounds.right()
                    || chip_bounds.top() < window_bounds.top()
                    || chip_bounds.bottom() > window_bounds.bottom()
                    || chip_bounds.top() < viewport.top() + px(24.0)
                    || chip_bounds.bottom() > viewport.bottom() - px(24.0)
                {
                    continue;
                }
                // Re-reveal the candidate row and confirm the chip keeps its
                // bounds and the colliding row is still visible, so nothing has
                // to scroll when recording is armed.
                let _ = reveal_shortcut_row(cx, window, candidate_row);
                let colliding_still_inside = selector_bounds(
                    cx,
                    window,
                    shortcut_row_selector(colliding_row),
                )
                .is_some_and(|bounds| {
                    bounds.top() >= window_bounds.top()
                        && bounds.bottom() <= window_bounds.bottom()
                });
                let stayed_in_place = selector_bounds(cx, window, selector)
                    .is_some_and(|bounds| bounds == chip_bounds);
                if colliding_still_inside && stayed_in_place {
                    pair_choice = Some((
                        candidate_row,
                        candidate_command,
                        key_index,
                        chip_bounds,
                        window_bounds,
                    ));
                    break;
                }
            }
            if pair_choice.is_some() {
                break;
            }
        }
        let (hovered_row, hovered_command, chip_index, chip_bounds, window_bounds) =
            pair_choice.expect(
                "the catalog should render a hoverable chip on a row above a raw-index-colliding row, with both rows visible together",
            );
        assert!(
            hovered_row < colliding_row,
            "the hovered row should render above the colliding row"
        );
        let hovered_before = draft_shortcut_keys(cx, window, hovered_command);
        {
            let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
            visual.simulate_mouse_move(chip_bounds.center(), None, Modifiers::none());
        }
        redraw_preferences(cx, window);
        assert_eq!(
            shortcut_chip_hovered(cx, window),
            Some((hovered_row, chip_index)),
            "hovering the row {hovered_row} chip at {:?} should make it the hovered chip",
            chip_bounds.center()
        );
        assert!(
            selector_rendered(cx, window, shortcut_remove_state_selector(true)),
            "the hovered chip should reveal its remove control"
        );

        // Arm recording for the colliding command and capture a non-conflicting
        // keystroke, with no pointer movement at all.
        const RECORDED_KEY: &str = "ctrl-alt-shift-k";
        assert!(
            !colliding_before.iter().any(|key| key == RECORDED_KEY),
            "the recorded keystroke must not already be bound to the colliding command"
        );
        record_shortcut_key_without_pointer(cx, window, colliding_command, RECORDED_KEY);

        let mut colliding_expected = colliding_before.clone();
        colliding_expected.push(RECORDED_KEY.to_string());
        assert_eq!(
            draft_shortcut_keys(cx, window, colliding_command),
            colliding_expected,
            "the captured keystroke should append to the colliding command in order"
        );
        assert_eq!(
            draft_shortcut_keys(cx, window, hovered_command),
            hovered_before,
            "capturing in another row must not change the hovered row's keys"
        );
        assert_eq!(
            shortcut_chip_hovered(cx, window),
            Some((hovered_row, chip_index)),
            "capturing in a lower row must keep the unchanged chip named as hovered"
        );
        assert!(
            selector_rendered(cx, window, shortcut_remove_state_selector(true)),
            "the unchanged hovered chip's remove control must stay painted clickable"
        );

        // The pointer still rests inside the chip's laid-out bounds.
        let _ = reveal_shortcut_row(cx, window, hovered_row);
        let chip_bounds_after = visible_selector_bounds(
            cx,
            window,
            window_bounds,
            shortcut_chip_selector(hovered_row, chip_index),
            "chip",
        );
        assert!(
            chip_bounds_after.contains(&chip_bounds.center()),
            "the hovered chip bounds {chip_bounds_after:?} should still contain the resting pointer {:?}",
            chip_bounds.center()
        );

        // Activate the remove control with a REAL pointer click at its center,
        // with no pointer leave/re-enter to re-arm hover.
        let remove_bounds = visible_selector_bounds(
            cx,
            window,
            window_bounds,
            shortcut_remove_selector(hovered_row, chip_index),
            "remove control",
        );
        assert!(
            remove_bounds.left() >= chip_bounds_after.left()
                && remove_bounds.right() <= chip_bounds_after.right()
                && remove_bounds.top() >= chip_bounds_after.top()
                && remove_bounds.bottom() <= chip_bounds_after.bottom(),
            "remove control {remove_bounds:?} should lie inside chip {chip_bounds_after:?}"
        );
        {
            let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
            visual.simulate_click(remove_bounds.center(), Modifiers::none());
        }
        redraw_preferences(cx, window);

        let mut hovered_expected = hovered_before.clone();
        hovered_expected.remove(chip_index);
        assert_eq!(
            draft_shortcut_keys(cx, window, hovered_command),
            hovered_expected,
            "clicking the revealed remove control removes exactly key index {chip_index}"
        );
        assert_eq!(
            draft_shortcut_keys(cx, window, colliding_command),
            colliding_expected,
            "removing a key from the hovered row must not touch the colliding command's keys"
        );
    }

    /// When capturing keystrokes in a row above the hovered chip causes that row
    /// to wrap and reflow the lower row downward, the hovered chip moves out from
    /// under the resting pointer, so the stored hover must be cleared and no
    /// stale revealed remove control left behind; re-hovering the moved chip
    /// reveals it again.
    #[gpui::test]
    async fn shortcut_capture_hover_clears_when_row_above_changes(cx: &mut TestAppContext) {
        let window = open_shortcuts_page_with_size(cx, gpui::size(px(720.0), px(900.0)));
        let ordered = PreferencesWindow::ordered_shortcut_definitions();
        assert!(
            ordered.len() > 1,
            "the shortcuts page should render more than one row"
        );

        let above_row = 0;
        let above_command = ordered[above_row].command;
        let above_before = draft_shortcut_keys(cx, window, above_command);
        let _ = reveal_shortcut_row(cx, window, above_row);
        let above_row_before = selector_bounds(cx, window, shortcut_row_selector(above_row))
            .expect("upper row should be rendered");

        // Pick a lower visible row with a rendered chip 0.
        let mut choice = None;
        for hovered_row in 1..ordered.len() {
            let hovered_command = ordered[hovered_row].command;
            let hovered_keys = draft_shortcut_keys(cx, window, hovered_command);
            if hovered_keys.is_empty() {
                continue;
            }
            let _ = reveal_shortcut_row(cx, window, hovered_row);
            let Some(row_bounds) =
                selector_bounds(cx, window, shortcut_row_selector(hovered_row))
            else {
                continue;
            };
            let window_bounds = preferences_window_bounds(cx, window);
            let selector = shortcut_chip_selector(hovered_row, 0);
            if let Some(bounds) = selector_bounds(cx, window, selector) {
                if bounds.left() >= window_bounds.left()
                    && bounds.right() <= window_bounds.right()
                    && bounds.top() >= window_bounds.top()
                    && bounds.bottom() <= window_bounds.bottom()
                {
                    choice = Some((hovered_row, hovered_command, bounds, row_bounds));
                    break;
                }
            }
        }
        let (hovered_row, _hovered_command, chip_bounds_before, row_bounds_before) =
            choice.expect("a chip 0 on a row below the first row should be fully visible");
        assert!(
            hovered_row > above_row,
            "the hovered row should render strictly below the upper row"
        );

        {
            let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
            visual.simulate_mouse_move(chip_bounds_before.center(), None, Modifiers::none());
        }
        redraw_preferences(cx, window);
        assert_eq!(
            shortcut_chip_hovered(cx, window),
            Some((hovered_row, 0)),
            "hovering the row {hovered_row} chip 0 at {:?} should make it the hovered chip",
            chip_bounds_before.center()
        );
        assert!(
            selector_rendered(cx, window, shortcut_remove_state_selector(true)),
            "the hovered chip should reveal its remove control"
        );

        // Drive the upper row into an actual reflow by recording enough distinct
        // valid non-conflicting keystrokes that its chips wrap onto at least one
        // additional line and push the lower row down.
        let candidates = [
            "ctrl-alt-shift-a",
            "ctrl-alt-shift-b",
            "ctrl-alt-shift-c",
            "ctrl-alt-shift-d",
            "ctrl-alt-shift-e",
            "ctrl-alt-shift-f",
            "ctrl-alt-shift-g",
            "ctrl-alt-shift-h",
            "ctrl-alt-shift-i",
            "ctrl-alt-shift-j",
            "ctrl-alt-shift-k",
            "ctrl-alt-shift-l",
            "ctrl-alt-shift-m",
            "ctrl-alt-shift-n",
            "ctrl-alt-shift-o",
            "ctrl-alt-shift-p",
        ];
        let mut expected_keys = above_before.clone();
        let mut reflowed = false;
        for key in candidates {
            if expected_keys.iter().any(|existing| existing == key) {
                continue;
            }
            record_shortcut_key_without_pointer(cx, window, above_command, key);
            expected_keys.push(key.to_string());
            let after_keys = draft_shortcut_keys(cx, window, above_command);
            assert_eq!(
                after_keys, expected_keys,
                "each captured keystroke should append to the upper row in order"
            );
            cx.run_until_parked();
            redraw_preferences(cx, window);

            let above_row_after = selector_bounds(cx, window, shortcut_row_selector(above_row))
                .expect("upper row should still be rendered");
            let row_bounds_after = selector_bounds(cx, window, shortcut_row_selector(hovered_row))
                .expect("lower row should still be rendered");
            let chip_bounds_after = selector_bounds(cx, window, shortcut_chip_selector(hovered_row, 0));
            if above_row_after.size.height > above_row_before.size.height
                && row_bounds_after.top() > row_bounds_before.top()
                && chip_bounds_after
                    .is_some_and(|after| after.top() != chip_bounds_before.top() || after.left() != chip_bounds_before.left())
            {
                reflowed = true;
                break;
            }
        }
        assert!(
            reflowed,
            "recording additional keystrokes on row {above_row} should wrap its chips and push row {hovered_row} down"
        );
        assert_ne!(
            draft_shortcut_keys(cx, window, above_command),
            above_before,
            "the row above's resolved keys should actually have changed"
        );

        let chip_bounds_after = selector_bounds(cx, window, shortcut_chip_selector(hovered_row, 0))
            .expect("the moved lower chip should still be rendered");
        let row_bounds_after = selector_bounds(cx, window, shortcut_row_selector(hovered_row))
            .expect("the moved lower row should still be rendered");
        assert!(
            row_bounds_after.top() > row_bounds_before.top()
                && (chip_bounds_after.top() != chip_bounds_before.top()
                    || chip_bounds_after.left() != chip_bounds_before.left()),
            "the lower row ({row_bounds_before:?} -> {row_bounds_after:?}) and chip ({chip_bounds_before:?} -> {chip_bounds_after:?}) should have moved due to reflow"
        );

        assert_eq!(
            shortcut_chip_hovered(cx, window),
            None,
            "a reflow moving the hovered chip out from under the pointer must drop the stored hover"
        );
        assert!(
            selector_rendered(cx, window, shortcut_remove_state_selector(false)),
            "no remove control should be left painted clickable after the hover is dropped"
        );
        assert!(
            !selector_rendered(cx, window, shortcut_remove_state_selector(true)),
            "a stale revealed remove control must not survive the reflow"
        );

        // Re-hover the moved chip at its new bounds center and confirm it reveals again.
        let _ = reveal_shortcut_row(cx, window, hovered_row);
        let window_bounds = preferences_window_bounds(cx, window);
        let chip_bounds_again = visible_selector_bounds(
            cx,
            window,
            window_bounds,
            shortcut_chip_selector(hovered_row, 0),
            "chip",
        );
        {
            let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
            visual.simulate_mouse_move(chip_bounds_again.center(), None, Modifiers::none());
        }
        redraw_preferences(cx, window);
        assert_eq!(
            shortcut_chip_hovered(cx, window),
            Some((hovered_row, 0)),
            "re-hovering the moved chip should make it the hovered chip"
        );
        assert!(
            selector_rendered(cx, window, shortcut_remove_state_selector(true)),
            "the moved chip should reveal its remove control once the pointer hovers it"
        );
    }

    /// Regression for the wide-window no-reflow capture bug: when capturing a
    /// keystroke in an upper row whose chips and recording prompt fit on a single
    /// line without changing row height or moving the lower hovered chip, the
    /// lower chip keeps its hover and its revealed remove control remains
    /// clickable without any pointer re-entry.
    #[gpui::test]
    async fn shortcut_capture_hover_no_reflow_keeps_lower_chip_clickable(
        cx: &mut TestAppContext,
    ) {
        let window = open_shortcuts_page_roomy(cx);
        let ordered = PreferencesWindow::ordered_shortcut_definitions();
        assert!(
            ordered.len() > 1,
            "the shortcuts page should render more than one row"
        );

        let above_row = 0;
        let above_command = ordered[above_row].command;
        let above_before = draft_shortcut_keys(cx, window, above_command);
        let _ = reveal_shortcut_row(cx, window, above_row);
        let above_row_before = selector_bounds(cx, window, shortcut_row_selector(above_row))
            .expect("upper row should be rendered");

        let mut choice = None;
        for hovered_row in 1..ordered.len() {
            let hovered_command = ordered[hovered_row].command;
            let hovered_keys = draft_shortcut_keys(cx, window, hovered_command);
            if hovered_keys.is_empty() {
                continue;
            }
            let _ = reveal_shortcut_row(cx, window, hovered_row);
            let Some(row_bounds) =
                selector_bounds(cx, window, shortcut_row_selector(hovered_row))
            else {
                continue;
            };
            let window_bounds = preferences_window_bounds(cx, window);
            let viewport = shortcuts_viewport_bounds(cx, window);
            let selector = shortcut_chip_selector(hovered_row, 0);
            if let Some(bounds) = selector_bounds(cx, window, selector) {
                let center = bounds.center();
                if center.x >= window_bounds.left()
                    && center.x <= window_bounds.right()
                    && center.y >= window_bounds.top()
                    && center.y <= window_bounds.bottom()
                    && center.x >= viewport.left()
                    && center.x <= viewport.right()
                    && center.y >= viewport.top()
                    && center.y <= viewport.bottom()
                {
                    choice = Some((hovered_row, hovered_command, bounds, row_bounds, window_bounds));
                    break;
                }
            }
        }
        let (hovered_row, hovered_command, chip_bounds_before, row_bounds_before, window_bounds) =
            choice.expect("a chip 0 below the first row should be fully visible inside the roomy viewport");
        let hovered_before = draft_shortcut_keys(cx, window, hovered_command);

        {
            let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
            visual.simulate_mouse_move(chip_bounds_before.center(), None, Modifiers::none());
        }
        redraw_preferences(cx, window);
        assert_eq!(
            shortcut_chip_hovered(cx, window),
            Some((hovered_row, 0)),
            "hovering the lower row's chip 0 should make it the hovered chip"
        );
        assert!(
            selector_rendered(cx, window, shortcut_remove_state_selector(true)),
            "the hovered chip should reveal its remove control"
        );

        // Arm Record on the upper row with no pointer movement and confirm it
        // fits on one line without changing painted height.
        const RECORDED_KEY: &str = "ctrl-alt-shift-k";
        assert!(
            !above_before.iter().any(|key| key == RECORDED_KEY),
            "the recorded keystroke must not already be bound to the upper command"
        );
        window
            .update(cx, |view, window, cx| {
                view.begin_recording_shortcut(above_command, &ClickEvent::default(), window, cx)
            })
            .expect("preferences window should be updateable");
        cx.run_until_parked();
        redraw_preferences(cx, window);
        let above_row_armed = selector_bounds(cx, window, shortcut_row_selector(above_row))
            .expect("upper row should still be rendered while armed");
        assert_eq!(
            above_row_armed.size.height, above_row_before.size.height,
            "arming Record in the roomy window should not change the upper row's painted height"
        );

        // Dispatch the valid non-conflicting keystroke through the production record path.
        cx.dispatch_keystroke(
            window.into(),
            Keystroke::parse(RECORDED_KEY).expect("recorded keystroke should parse"),
        );
        cx.run_until_parked();
        redraw_preferences(cx, window);

        let mut above_expected = above_before.clone();
        above_expected.push(RECORDED_KEY.to_string());
        assert_eq!(
            draft_shortcut_keys(cx, window, above_command),
            above_expected,
            "the captured keystroke should append to the upper row in order"
        );
        assert_eq!(
            draft_shortcut_keys(cx, window, hovered_command),
            hovered_before,
            "capturing in the upper row must not change the lower row's keys"
        );

        let above_row_after = selector_bounds(cx, window, shortcut_row_selector(above_row))
            .expect("upper row should still be rendered after capture");
        let row_bounds_after = selector_bounds(cx, window, shortcut_row_selector(hovered_row))
            .expect("lower row should still be rendered after capture");
        let chip_bounds_after = visible_selector_bounds(
            cx,
            window,
            window_bounds,
            shortcut_chip_selector(hovered_row, 0),
            "chip",
        );
        assert_eq!(
            above_row_after.size.height, above_row_before.size.height,
            "capturing in the roomy window should not change the upper row's painted height"
        );
        assert_eq!(
            row_bounds_after, row_bounds_before,
            "capturing without reflow should not move the lower row"
        );
        assert_eq!(
            chip_bounds_after, chip_bounds_before,
            "capturing without reflow should not move the lower chip"
        );
        assert_eq!(
            shortcut_chip_hovered(cx, window),
            Some((hovered_row, 0)),
            "a no-reflow capture in an upper row must keep the lower chip hovered"
        );
        assert!(
            selector_rendered(cx, window, shortcut_remove_state_selector(true)),
            "the lower chip's revealed remove control must stay painted clickable"
        );

        // Click the revealed remove control with a real pointer click and no pointer re-entry.
        let remove_bounds = visible_selector_bounds(
            cx,
            window,
            window_bounds,
            shortcut_remove_selector(hovered_row, 0),
            "remove control",
        );
        assert!(
            remove_bounds.left() >= chip_bounds_after.left()
                && remove_bounds.right() <= chip_bounds_after.right()
                && remove_bounds.top() >= chip_bounds_after.top()
                && remove_bounds.bottom() <= chip_bounds_after.bottom(),
            "remove control {remove_bounds:?} should lie inside chip {chip_bounds_after:?}"
        );
        {
            let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
            visual.simulate_click(remove_bounds.center(), Modifiers::none());
        }
        redraw_preferences(cx, window);

        let mut hovered_expected = hovered_before.clone();
        hovered_expected.remove(0);
        assert_eq!(
            draft_shortcut_keys(cx, window, hovered_command),
            hovered_expected,
            "clicking the revealed remove control should remove exactly key index 0"
        );
        assert_eq!(
            draft_shortcut_keys(cx, window, above_command),
            above_expected,
            "removing a key from the lower row must not touch the upper row's keys"
        );
    }

    /// After a keyboard-activated no-op Reset preserves hover on a chip in
    /// another row, a single real pointer move straight to empty background
    /// (without crossing any other chip) must reconcile and clear the hover latch
    /// even if GPUI swallowed the modality-driven hover-end.
    #[gpui::test]
    async fn shortcut_hover_reconcile_clears_after_swallowed_keyboard_hover_end(
        cx: &mut TestAppContext,
    ) {
        use crate::components::ShortcutCommand;

        let window = open_shortcuts_page_roomy(cx);
        let a = ShortcutCommand::SaveDocument;
        let b = ShortcutCommand::Copy;
        let a_row = shortcut_row_index(a);
        let b_row = shortcut_row_index(b);
        assert_ne!(a_row, b_row, "reset and hovered rows must be distinct rows");

        let a_defaults = draft_shortcut_keys(cx, window, a);
        let b_before = draft_shortcut_keys(cx, window, b);
        assert!(
            !b_before.is_empty(),
            "copy should resolve at least one platform default keystroke"
        );

        let _a_row_bounds = reveal_shortcut_row(cx, window, a_row);
        let _b_row_bounds = reveal_shortcut_row(cx, window, b_row);
        let window_bounds = preferences_window_bounds(cx, window);
        let b_chip_selector = shortcut_chip_selector(b_row, 0);
        let b_chip_bounds =
            visible_selector_bounds(cx, window, window_bounds, b_chip_selector, "chip");
        {
            let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
            visual.simulate_mouse_move(b_chip_bounds.center(), None, Modifiers::none());
        }
        redraw_preferences(cx, window);
        assert_eq!(
            shortcut_chip_hovered(cx, window),
            Some((b_row, 0)),
            "hovering chip {b_chip_selector} at {:?} should make it the hovered chip",
            b_chip_bounds.center()
        );
        assert!(
            selector_rendered(cx, window, shortcut_remove_state_selector(true)),
            "B's hovered chip should reveal its remove control"
        );

        // Focus A's Reset button through the production focus path without
        // moving the pointer off B's chip, then activate Reset with Enter.
        let reset_key = format!("prefs-tab-shortcut-{a_row}-reset");
        window
            .update(cx, |view, window, cx| {
                view.focus_clicked_tab(&reset_key, window, cx)
            })
            .expect("preferences window should be updateable");
        redraw_preferences(cx, window);
        assert_eq!(
            focused_stop_key(cx, window).as_deref(),
            Some(reset_key.as_str()),
            "focus should sit on A's Reset button"
        );

        cx.dispatch_keystroke(window.into(), Keystroke::parse("enter").unwrap());
        cx.run_until_parked();
        redraw_preferences(cx, window);

        assert_eq!(
            draft_shortcut_keys(cx, window, a),
            a_defaults,
            "Reset on a defaults command should leave its draft keys unchanged"
        );
        assert_eq!(
            draft_shortcut_keys(cx, window, b),
            b_before,
            "a no-op Reset in another row must not touch B's draft keys"
        );
        assert_eq!(
            shortcut_chip_hovered(cx, window),
            Some((b_row, 0)),
            "the resting-pointer hover reveal should stay intact after a no-op Reset"
        );
        assert!(
            selector_rendered(cx, window, shortcut_remove_state_selector(true)),
            "B's hovered chip remove control should still render revealed"
        );

        // Move the pointer in a single real move straight to empty background
        // in the left navigation column without crossing any other chip.
        let empty_point = gpui::point(
            window_bounds.origin.x + px(10.0),
            window_bounds.origin.y + window_bounds.size.height * 0.5,
        );
        {
            let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
            visual.simulate_mouse_move(empty_point, None, Modifiers::none());
        }
        cx.run_until_parked();
        redraw_preferences(cx, window);

        assert_eq!(
            shortcut_chip_hovered(cx, window),
            None,
            "moving the pointer to empty background must clear the hovered chip latch"
        );
        assert!(
            selector_rendered(cx, window, shortcut_remove_state_selector(false)),
            "remove controls should render inactive after leaving the chip"
        );
        assert!(
            !selector_rendered(cx, window, shortcut_remove_state_selector(true)),
            "no remove control should remain revealed after leaving the chip"
        );
        let b_remove_bounds = selector_bounds(cx, window, shortcut_remove_selector(b_row, 0))
            .expect("B chip 0 remove control should still be laid out");
        assert!(
            b_remove_bounds.size.width > px(0.0) && b_remove_bounds.size.height > px(0.0),
            "B chip 0 remove control should have non-zero laid out bounds, got {b_remove_bounds:?}"
        );
    }

    /// Leaving and re-entering the Shortcuts page via the keyboard without
    /// moving the pointer must drop any latched chip hover so no chip renders
    /// revealed until the pointer actually moves onto it again.
    #[gpui::test]
    async fn shortcut_hover_reconcile_clears_across_keyboard_page_switch(
        cx: &mut TestAppContext,
    ) {
        use crate::components::ShortcutCommand;

        let window = open_shortcuts_page_roomy(cx);
        let command = ShortcutCommand::Copy;
        let row = shortcut_row_index(command);
        let _row_bounds = reveal_shortcut_row(cx, window, row);
        let window_bounds = preferences_window_bounds(cx, window);
        let chip_selector = shortcut_chip_selector(row, 0);
        let chip_bounds =
            visible_selector_bounds(cx, window, window_bounds, chip_selector, "chip");
        {
            let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
            visual.simulate_mouse_move(chip_bounds.center(), None, Modifiers::none());
        }
        redraw_preferences(cx, window);
        assert_eq!(
            shortcut_chip_hovered(cx, window),
            Some((row, 0)),
            "hovering chip {chip_selector} should make it the hovered chip"
        );
        assert!(
            selector_rendered(cx, window, shortcut_remove_state_selector(true)),
            "hovered chip should reveal its remove control"
        );

        // Leave the Shortcuts page via the production keyboard nav path without
        // moving the pointer.
        window
            .update(cx, |view, window, cx| window.focus(&view.focus_handle, cx))
            .expect("preferences window should be updateable");
        cx.dispatch_keystroke(window.into(), Keystroke::parse("up").unwrap());
        cx.run_until_parked();
        redraw_preferences(cx, window);
        assert_ne!(
            window
                .read_with(cx, |view, _| view.nav)
                .expect("preferences window should be readable"),
            PreferencesNav::Shortcuts,
            "up should leave the shortcuts page"
        );
        assert_eq!(
            shortcut_chip_hovered(cx, window),
            None,
            "leaving the shortcuts page must drop the hovered chip latch"
        );
        assert!(
            !selector_rendered(cx, window, shortcut_remove_state_selector(true)),
            "no remove control should render revealed off the shortcuts page"
        );

        // Re-enter the Shortcuts page via the keyboard without moving the pointer.
        cx.dispatch_keystroke(window.into(), Keystroke::parse("down").unwrap());
        cx.run_until_parked();
        redraw_preferences(cx, window);
        assert_eq!(
            window
                .read_with(cx, |view, _| view.nav)
                .expect("preferences window should be readable"),
            PreferencesNav::Shortcuts,
            "down should return to the shortcuts page"
        );
        assert_eq!(
            shortcut_chip_hovered(cx, window),
            None,
            "re-entering the shortcuts page without moving the pointer must not restore a stale hover"
        );
        assert!(
            selector_rendered(cx, window, shortcut_remove_state_selector(false)),
            "remove controls should render inactive upon re-entering shortcuts"
        );
        assert!(
            !selector_rendered(cx, window, shortcut_remove_state_selector(true)),
            "no chip should render revealed until the pointer actually hovers it"
        );

        // Hovering the chip again restores the reveal.
        let _row_bounds_again = reveal_shortcut_row(cx, window, row);
        let window_bounds = preferences_window_bounds(cx, window);
        let chip_bounds_again =
            visible_selector_bounds(cx, window, window_bounds, chip_selector, "chip");
        let rehover_point = gpui::point(
            chip_bounds_again.center().x + px(1.0),
            chip_bounds_again.center().y,
        );
        {
            let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
            visual.simulate_mouse_move(rehover_point, None, Modifiers::none());
        }
        redraw_preferences(cx, window);
        assert_eq!(
            shortcut_chip_hovered(cx, window),
            Some((row, 0)),
            "hovering the chip again should make it the hovered chip"
        );
        assert!(
            selector_rendered(cx, window, shortcut_remove_state_selector(true)),
            "hover reveal should work again after moving the pointer onto the chip"
        );
    }
}
