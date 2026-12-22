//! Action definitions and key bindings for both block editing and app-level
//! window/menu commands.
//!
//! Text-editing actions are scoped to the `"BlockEditor"` key context on each
//! block. Window and menu commands use global bindings so they remain
//! available even when focus is on non-block UI such as dialogs or buttons.

use std::collections::{BTreeMap, BTreeSet};

use gpui::*;
use schemars::JsonSchema;
use serde::Deserialize;

actions!(
    velotype,
    [
        Newline,
        DeleteBack,
        Delete,
        WordDeleteBack,
        WordDeleteForward,
        DeleteToLineStart,
        DeleteToLineEnd,
        FocusPrev,
        FocusNext,
        MoveLeft,
        MoveRight,
        WordMoveLeft,
        WordMoveRight,
        Home,
        End,
        BlockUp,
        BlockDown,
        PageUp,
        PageDown,
        JumpToTop,
        JumpToBottom,
        SelectLeft,
        SelectRight,
        WordSelectLeft,
        WordSelectRight,
        SelectHome,
        SelectEnd,
        SelectUp,
        SelectDown,
        SelectPageUp,
        SelectPageDown,
        SelectBlockUp,
        SelectBlockDown,
        SelectDocumentStart,
        SelectDocumentEnd,
        SelectAll,
        Copy,
        Cut,
        Paste,
        Undo,
        Redo,
        BoldSelection,
        ItalicSelection,
        UnderlineSelection,
        CodeSelection,
        IndentBlock,
        OutdentBlock,
        ExitCodeBlock,
        SaveDocument,
        NewWindow,
        OpenFile,
        OpenFolder,
        OpenPreferences,
        NoRecentFiles,
        SaveDocumentAs,
        ExportHtml,
        ExportPdf,
        AddLanguageConfig,
        AddThemeConfig,
        QuitApplication,
        CloseWindow,
        CheckForUpdates,
        ShowAbout,
        InstallCliTool,
        UninstallCliTool,
        DismissTransientUi,
        ToggleViewMode,
        ToggleWorkspace,
        CycleWorkspaceFocus,
        SelectNextWindow,
        SelectPreviousWindow,
        Find,
        FindNext,
        FindPrevious,
        Replace,
        ReplaceAll,
    ]
);

/// Selects a theme from the app-level theme registry.
#[derive(Clone, Debug, PartialEq, Deserialize, JsonSchema, gpui::Action)]
#[action(namespace = velotype)]
#[serde(deny_unknown_fields)]
pub struct SelectTheme {
    /// Stable theme id from the built-in theme catalog.
    pub theme_id: String,
}

/// Selects a UI language from the app-level language registry.
#[derive(Clone, Debug, PartialEq, Deserialize, JsonSchema, gpui::Action)]
#[action(namespace = velotype)]
#[serde(deny_unknown_fields)]
pub struct SelectLanguage {
    /// Stable language id from the built-in language catalog.
    pub language_id: String,
}

/// Opens a previously recorded Markdown file path.
#[derive(Clone, Debug, PartialEq, Deserialize, JsonSchema, gpui::Action)]
#[action(namespace = velotype)]
#[serde(deny_unknown_fields)]
pub struct OpenRecentFile {
    /// Path stored in Velotype's recent-file history.
    pub path: String,
}

/// Group used to organize editable shortcuts in preferences.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum ShortcutCategory {
    /// Document and window commands.
    File,
    /// Text and clipboard commands.
    Edit,
    /// Caret, selection, and view navigation.
    Navigation,
    /// Inline text formatting commands.
    Formatting,
    /// Block structure commands.
    Block,
    /// Commands outside the other groups.
    Other,
}

/// Command identity for shortcut configuration and GPUI action binding.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum ShortcutCommand {
    /// Insert a line break or split the current block.
    Newline,
    /// Delete backward from the caret.
    DeleteBack,
    /// Delete forward from the caret.
    Delete,
    /// Delete the preceding word.
    WordDeleteBack,
    /// Delete the following word.
    WordDeleteForward,
    /// Delete from the caret to the start of the line.
    DeleteToLineStart,
    /// Delete from the caret to the end of the line.
    DeleteToLineEnd,
    /// Focus the previous block.
    FocusPrev,
    /// Focus the next block.
    FocusNext,
    /// Move the caret left.
    MoveLeft,
    /// Move the caret right.
    MoveRight,
    /// Move the caret one word left.
    WordMoveLeft,
    /// Move the caret one word right.
    WordMoveRight,
    /// Move to the start of the current line.
    Home,
    /// Move to the end of the current line.
    End,
    /// Move to the preceding block.
    BlockUp,
    /// Move to the following block.
    BlockDown,
    /// Move one page upward.
    PageUp,
    /// Move one page downward.
    PageDown,
    /// Move to the start of the document.
    JumpToTop,
    /// Move to the end of the document.
    JumpToBottom,
    /// Extend the selection left.
    SelectLeft,
    /// Extend the selection right.
    SelectRight,
    /// Extend the selection one word left.
    WordSelectLeft,
    /// Extend the selection one word right.
    WordSelectRight,
    /// Extend the selection to the start of the line.
    SelectHome,
    /// Extend the selection to the end of the line.
    SelectEnd,
    /// Extend the selection one visual line upward.
    SelectUp,
    /// Extend the selection one visual line downward.
    SelectDown,
    /// Extend the selection one page upward.
    SelectPageUp,
    /// Extend the selection one page downward.
    SelectPageDown,
    /// Extend the selection to the preceding block.
    SelectBlockUp,
    /// Extend the selection to the following block.
    SelectBlockDown,
    /// Extend the selection to the start of the document.
    SelectDocumentStart,
    /// Extend the selection to the end of the document.
    SelectDocumentEnd,
    /// Cycle through the editor's select-all scopes.
    SelectAll,
    /// Copy the current selection.
    Copy,
    /// Cut the current selection.
    Cut,
    /// Paste clipboard content.
    Paste,
    /// Undo the latest edit.
    Undo,
    /// Redo the latest undone edit.
    Redo,
    /// Toggle bold formatting on the selection.
    BoldSelection,
    /// Toggle italic formatting on the selection.
    ItalicSelection,
    /// Toggle underline formatting on the selection.
    UnderlineSelection,
    /// Toggle inline code formatting on the selection.
    CodeSelection,
    /// Increase block indentation.
    IndentBlock,
    /// Decrease block indentation.
    OutdentBlock,
    /// Leave a fenced code block.
    ExitCodeBlock,
    /// Save the current document.
    SaveDocument,
    /// Save the document under a chosen path.
    SaveDocumentAs,
    /// Open a new editor window.
    NewWindow,
    /// Prompt to open a document.
    OpenFile,
    OpenFolder,
    OpenPreferences,
    /// Request guarded application quit.
    QuitApplication,
    /// Request closing the current window.
    CloseWindow,
    /// Dismiss transient editor UI.
    DismissTransientUi,
    /// Toggle the editor's view mode.
    ToggleViewMode,
    /// Toggle workspace visibility.
    ToggleWorkspace,
    CycleWorkspaceFocus,
    SelectNextWindow,
    SelectPreviousWindow,
    Find,
    FindNext,
    FindPrevious,
    Replace,
    ReplaceAll,
}

/// Host platform used to resolve default shortcut keystrokes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ShortcutPlatform {
    /// macOS modifier conventions (cmd/alt).
    Macos,
    /// Windows/Linux modifier conventions (ctrl).
    Windows,
}

/// Returns the shortcut platform of the host this binary runs on.
pub(crate) fn current_shortcut_platform() -> ShortcutPlatform {
    if cfg!(target_os = "macos") {
        ShortcutPlatform::Macos
    } else {
        ShortcutPlatform::Windows
    }
}

/// Returns the per-platform default keystrokes for commands whose bindings
/// diverge between hosts. Commands absent from this table keep their
/// `default_keys` entry in `SHORTCUT_DEFINITIONS` on every platform.
fn platform_default_keys(
    command: ShortcutCommand,
    platform: ShortcutPlatform,
) -> Option<&'static [&'static str]> {
    let (macos_keys, windows_keys): (&'static [&'static str], &'static [&'static str]) =
        match command {
            ShortcutCommand::WordMoveLeft => (&["alt-left"], &["ctrl-left"]),
            ShortcutCommand::WordMoveRight => (&["alt-right"], &["ctrl-right"]),
            ShortcutCommand::WordSelectLeft => (&["alt-shift-left"], &["ctrl-shift-left"]),
            ShortcutCommand::WordSelectRight => (&["alt-shift-right"], &["ctrl-shift-right"]),
            ShortcutCommand::WordDeleteBack => (&["alt-backspace"], &["ctrl-backspace"]),
            ShortcutCommand::WordDeleteForward => (&["alt-delete"], &["ctrl-delete"]),
            // Delete-to-line-edge commands ship macOS defaults only for now.
            ShortcutCommand::DeleteToLineStart => (&["cmd-delete"], &[]),
            ShortcutCommand::DeleteToLineEnd => (&["ctrl-k"], &[]),
            // Apple/extended keyboards (and fn-left/fn-right on compact
            // keyboards) emit home/end, so the physical keys must stay bound
            // on macOS alongside the macOS-conventional defaults.
            ShortcutCommand::Home => (&["cmd-left", "ctrl-a", "home"], &["home"]),
            ShortcutCommand::End => (&["cmd-right", "ctrl-e", "end"], &["end"]),
            ShortcutCommand::SelectHome => (&["cmd-shift-left", "shift-home"], &["shift-home"]),
            ShortcutCommand::SelectEnd => (&["cmd-shift-right", "shift-end"], &["shift-end"]),
            ShortcutCommand::BlockUp => (&["alt-up"], &["ctrl-up"]),
            ShortcutCommand::BlockDown => (&["alt-down"], &["ctrl-down"]),
            // Block-scoped selection extends BlockUp/BlockDown with shift.
            ShortcutCommand::SelectBlockUp => (&["alt-shift-up"], &["ctrl-shift-up"]),
            ShortcutCommand::SelectBlockDown => (&["alt-shift-down"], &["ctrl-shift-down"]),
            ShortcutCommand::JumpToTop => (&["cmd-up"], &["ctrl-home"]),
            ShortcutCommand::JumpToBottom => (&["cmd-down"], &["ctrl-end"]),
            // Document-scoped selection extends JumpToTop/JumpToBottom with shift.
            ShortcutCommand::SelectDocumentStart => (&["cmd-shift-up"], &["ctrl-shift-home"]),
            ShortcutCommand::SelectDocumentEnd => (&["cmd-shift-down"], &["ctrl-shift-end"]),
            ShortcutCommand::SelectAll => (&["cmd-a"], &["ctrl-a"]),
            ShortcutCommand::Delete => (&["delete", "ctrl-d"], &["delete"]),
            _ => return None,
        };
    Some(match platform {
        ShortcutPlatform::Macos => macos_keys,
        ShortcutPlatform::Windows => windows_keys,
    })
}

/// Shortcut metadata used for defaults, preference labels, and binding context.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ShortcutDefinition {
    /// Command represented by this definition.
    pub(crate) command: ShortcutCommand,
    /// Stable key used in persisted shortcut preferences.
    pub(crate) id: &'static str,
    /// Group displayed in shortcut preferences.
    pub(crate) category: ShortcutCategory,
    /// Platform-specific fallback keystrokes.
    pub(crate) default_keys: &'static [&'static str],
    /// GPUI key context, or `None` for a global command.
    pub(crate) context: Option<&'static str>,
}

/// GPUI key context shared by block-editing commands.
const BLOCK_CONTEXT: Option<&str> = Some("BlockEditor");
/// Current persisted identifier for the unified select-all action.
const SELECT_ALL_ID: &str = "select_all";
/// Older preference identifiers migrated to unified select-all.
const LEGACY_SELECT_ALL_IDS: &[&str] = &[
    "select_all_source_text",
    "select_focused_block_text_rendered",
];

// On macOS cmd-q is the system quit shortcut; Windows/Linux use Alt+F4 (OS-handled).
#[cfg(target_os = "macos")]
/// macOS application quit binding.
const QUIT_APPLICATION_DEFAULT_KEYS: &[&str] = &["cmd-q"];
#[cfg(not(target_os = "macos"))]
/// Empty app-level quit binding on platforms with OS-managed quit keys.
const QUIT_APPLICATION_DEFAULT_KEYS: &[&str] = &[];

// On macOS cmd-w closes the current window; no app-level binding needed on other platforms.
#[cfg(target_os = "macos")]
/// macOS current-window close binding.
const CLOSE_WINDOW_DEFAULT_KEYS: &[&str] = &["cmd-w"];
#[cfg(not(target_os = "macos"))]
/// Non-macOS current-window close binding.
const CLOSE_WINDOW_DEFAULT_KEYS: &[&str] = &["ctrl-q"];

// Delete-to-line commands currently ship macOS defaults only; other platforms
// intentionally start with an empty binding list.
#[cfg(target_os = "macos")]
/// macOS delete-to-line-start binding.
const DELETE_TO_LINE_START_DEFAULT_KEYS: &[&str] = &["cmd-delete"];
#[cfg(not(target_os = "macos"))]
/// Empty delete-to-line-start binding on platforms without a default.
const DELETE_TO_LINE_START_DEFAULT_KEYS: &[&str] = &[];
#[cfg(target_os = "macos")]
/// macOS delete-to-line-end binding.
const DELETE_TO_LINE_END_DEFAULT_KEYS: &[&str] = &["ctrl-k"];
#[cfg(not(target_os = "macos"))]
/// Empty delete-to-line-end binding on platforms without a default.
const DELETE_TO_LINE_END_DEFAULT_KEYS: &[&str] = &[];

/// Canonical command catalog and default key assignments.
const SHORTCUT_DEFINITIONS: &[ShortcutDefinition] = &[
    ShortcutDefinition {
        command: ShortcutCommand::Newline,
        id: "newline",
        category: ShortcutCategory::Block,
        default_keys: &["enter"],
        context: BLOCK_CONTEXT,
    },
    ShortcutDefinition {
        command: ShortcutCommand::DeleteBack,
        id: "delete_back",
        category: ShortcutCategory::Edit,
        default_keys: &["backspace"],
        context: BLOCK_CONTEXT,
    },
    ShortcutDefinition {
        command: ShortcutCommand::Delete,
        id: "delete",
        category: ShortcutCategory::Edit,
        default_keys: &["delete"],
        context: BLOCK_CONTEXT,
    },
    ShortcutDefinition {
        command: ShortcutCommand::WordDeleteBack,
        id: "word_delete_back",
        category: ShortcutCategory::Edit,
        default_keys: &["ctrl-backspace", "alt-backspace"],
        context: BLOCK_CONTEXT,
    },
    ShortcutDefinition {
        command: ShortcutCommand::WordDeleteForward,
        id: "word_delete_forward",
        category: ShortcutCategory::Edit,
        default_keys: &["ctrl-delete", "alt-delete"],
        context: BLOCK_CONTEXT,
    },
    ShortcutDefinition {
        command: ShortcutCommand::DeleteToLineStart,
        id: "delete_to_line_start",
        category: ShortcutCategory::Edit,
        default_keys: DELETE_TO_LINE_START_DEFAULT_KEYS,
        context: BLOCK_CONTEXT,
    },
    ShortcutDefinition {
        command: ShortcutCommand::DeleteToLineEnd,
        id: "delete_to_line_end",
        category: ShortcutCategory::Edit,
        default_keys: DELETE_TO_LINE_END_DEFAULT_KEYS,
        context: BLOCK_CONTEXT,
    },
    ShortcutDefinition {
        command: ShortcutCommand::FocusPrev,
        id: "focus_prev",
        category: ShortcutCategory::Navigation,
        default_keys: &["up"],
        context: BLOCK_CONTEXT,
    },
    ShortcutDefinition {
        command: ShortcutCommand::FocusNext,
        id: "focus_next",
        category: ShortcutCategory::Navigation,
        default_keys: &["down"],
        context: BLOCK_CONTEXT,
    },
    ShortcutDefinition {
        command: ShortcutCommand::MoveLeft,
        id: "move_left",
        category: ShortcutCategory::Navigation,
        default_keys: &["left"],
        context: BLOCK_CONTEXT,
    },
    ShortcutDefinition {
        command: ShortcutCommand::MoveRight,
        id: "move_right",
        category: ShortcutCategory::Navigation,
        default_keys: &["right"],
        context: BLOCK_CONTEXT,
    },
    ShortcutDefinition {
        command: ShortcutCommand::WordMoveLeft,
        id: "word_move_left",
        category: ShortcutCategory::Navigation,
        default_keys: &["ctrl-left", "alt-left"],
        context: BLOCK_CONTEXT,
    },
    ShortcutDefinition {
        command: ShortcutCommand::WordMoveRight,
        id: "word_move_right",
        category: ShortcutCategory::Navigation,
        default_keys: &["ctrl-right", "alt-right"],
        context: BLOCK_CONTEXT,
    },
    ShortcutDefinition {
        command: ShortcutCommand::Home,
        id: "home",
        category: ShortcutCategory::Navigation,
        default_keys: &["home"],
        context: BLOCK_CONTEXT,
    },
    ShortcutDefinition {
        command: ShortcutCommand::End,
        id: "end",
        category: ShortcutCategory::Navigation,
        default_keys: &["end"],
        context: BLOCK_CONTEXT,
    },
    ShortcutDefinition {
        command: ShortcutCommand::BlockUp,
        id: "block_up",
        category: ShortcutCategory::Navigation,
        default_keys: &["ctrl-up", "alt-up"],
        context: BLOCK_CONTEXT,
    },
    ShortcutDefinition {
        command: ShortcutCommand::BlockDown,
        id: "block_down",
        category: ShortcutCategory::Navigation,
        default_keys: &["ctrl-down", "alt-down"],
        context: BLOCK_CONTEXT,
    },
    // Page scroll and document jumps operate on the editor viewport rather than
    // a single block, so they use global bindings (no context) and stay active
    // in both Rendered and Source mode.
    ShortcutDefinition {
        command: ShortcutCommand::PageUp,
        id: "page_up",
        category: ShortcutCategory::Navigation,
        default_keys: &["pageup"],
        context: None,
    },
    ShortcutDefinition {
        command: ShortcutCommand::PageDown,
        id: "page_down",
        category: ShortcutCategory::Navigation,
        default_keys: &["pagedown"],
        context: None,
    },
    // Page-extending selection shares the viewport-wide bindings above: the
    // selection may span blocks, so it stays active in both view modes.
    ShortcutDefinition {
        command: ShortcutCommand::SelectPageUp,
        id: "select_page_up",
        category: ShortcutCategory::Navigation,
        default_keys: &["shift-pageup"],
        context: None,
    },
    ShortcutDefinition {
        command: ShortcutCommand::SelectPageDown,
        id: "select_page_down",
        category: ShortcutCategory::Navigation,
        default_keys: &["shift-pagedown"],
        context: None,
    },
    ShortcutDefinition {
        command: ShortcutCommand::JumpToTop,
        id: "jump_to_top",
        category: ShortcutCategory::Navigation,
        default_keys: &["ctrl-home", "cmd-up"],
        context: None,
    },
    ShortcutDefinition {
        command: ShortcutCommand::JumpToBottom,
        id: "jump_to_bottom",
        category: ShortcutCategory::Navigation,
        default_keys: &["ctrl-end", "cmd-down"],
        context: None,
    },
    ShortcutDefinition {
        command: ShortcutCommand::SelectLeft,
        id: "select_left",
        category: ShortcutCategory::Navigation,
        default_keys: &["shift-left"],
        context: BLOCK_CONTEXT,
    },
    ShortcutDefinition {
        command: ShortcutCommand::SelectRight,
        id: "select_right",
        category: ShortcutCategory::Navigation,
        default_keys: &["shift-right"],
        context: BLOCK_CONTEXT,
    },
    ShortcutDefinition {
        command: ShortcutCommand::WordSelectLeft,
        id: "word_select_left",
        category: ShortcutCategory::Navigation,
        default_keys: &["ctrl-shift-left", "alt-shift-left"],
        context: BLOCK_CONTEXT,
    },
    ShortcutDefinition {
        command: ShortcutCommand::WordSelectRight,
        id: "word_select_right",
        category: ShortcutCategory::Navigation,
        default_keys: &["ctrl-shift-right", "alt-shift-right"],
        context: BLOCK_CONTEXT,
    },
    ShortcutDefinition {
        command: ShortcutCommand::SelectHome,
        id: "select_home",
        category: ShortcutCategory::Navigation,
        default_keys: &["shift-home"],
        context: BLOCK_CONTEXT,
    },
    ShortcutDefinition {
        command: ShortcutCommand::SelectEnd,
        id: "select_end",
        category: ShortcutCategory::Navigation,
        default_keys: &["shift-end"],
        context: BLOCK_CONTEXT,
    },
    ShortcutDefinition {
        command: ShortcutCommand::SelectUp,
        id: "select_up",
        category: ShortcutCategory::Navigation,
        default_keys: &["shift-up"],
        context: BLOCK_CONTEXT,
    },
    ShortcutDefinition {
        command: ShortcutCommand::SelectDown,
        id: "select_down",
        category: ShortcutCategory::Navigation,
        default_keys: &["shift-down"],
        context: BLOCK_CONTEXT,
    },
    ShortcutDefinition {
        command: ShortcutCommand::SelectBlockUp,
        id: "select_block_up",
        category: ShortcutCategory::Navigation,
        default_keys: &["ctrl-shift-up", "alt-shift-up"],
        context: BLOCK_CONTEXT,
    },
    ShortcutDefinition {
        command: ShortcutCommand::SelectBlockDown,
        id: "select_block_down",
        category: ShortcutCategory::Navigation,
        default_keys: &["ctrl-shift-down", "alt-shift-down"],
        context: BLOCK_CONTEXT,
    },
    ShortcutDefinition {
        command: ShortcutCommand::SelectDocumentStart,
        id: "select_document_start",
        category: ShortcutCategory::Navigation,
        default_keys: &["ctrl-shift-home", "cmd-shift-up"],
        context: BLOCK_CONTEXT,
    },
    ShortcutDefinition {
        command: ShortcutCommand::SelectDocumentEnd,
        id: "select_document_end",
        category: ShortcutCategory::Navigation,
        default_keys: &["ctrl-shift-end", "cmd-shift-down"],
        context: BLOCK_CONTEXT,
    },
    ShortcutDefinition {
        command: ShortcutCommand::SelectAll,
        id: SELECT_ALL_ID,
        category: ShortcutCategory::Edit,
        default_keys: &["cmd-a", "ctrl-a"],
        context: BLOCK_CONTEXT,
    },
    ShortcutDefinition {
        command: ShortcutCommand::Copy,
        id: "copy",
        category: ShortcutCategory::Edit,
        default_keys: &["cmd-c", "ctrl-c"],
        context: BLOCK_CONTEXT,
    },
    ShortcutDefinition {
        command: ShortcutCommand::Cut,
        id: "cut",
        category: ShortcutCategory::Edit,
        default_keys: &["cmd-x", "ctrl-x"],
        context: BLOCK_CONTEXT,
    },
    ShortcutDefinition {
        command: ShortcutCommand::Paste,
        id: "paste",
        category: ShortcutCategory::Edit,
        default_keys: &["cmd-v", "ctrl-v"],
        context: BLOCK_CONTEXT,
    },
    ShortcutDefinition {
        command: ShortcutCommand::Undo,
        id: "undo",
        category: ShortcutCategory::Edit,
        default_keys: &["cmd-z", "ctrl-z"],
        context: BLOCK_CONTEXT,
    },
    ShortcutDefinition {
        command: ShortcutCommand::Redo,
        id: "redo",
        category: ShortcutCategory::Edit,
        default_keys: &["cmd-shift-z", "ctrl-y"],
        context: BLOCK_CONTEXT,
    },
    ShortcutDefinition {
        command: ShortcutCommand::BoldSelection,
        id: "bold_selection",
        category: ShortcutCategory::Formatting,
        default_keys: &["cmd-b", "ctrl-b"],
        context: BLOCK_CONTEXT,
    },
    ShortcutDefinition {
        command: ShortcutCommand::ItalicSelection,
        id: "italic_selection",
        category: ShortcutCategory::Formatting,
        default_keys: &["cmd-i", "ctrl-i"],
        context: BLOCK_CONTEXT,
    },
    ShortcutDefinition {
        command: ShortcutCommand::UnderlineSelection,
        id: "underline_selection",
        category: ShortcutCategory::Formatting,
        default_keys: &["cmd-u", "ctrl-u"],
        context: BLOCK_CONTEXT,
    },
    ShortcutDefinition {
        command: ShortcutCommand::CodeSelection,
        id: "code_selection",
        category: ShortcutCategory::Formatting,
        // cmd-` is reserved for macOS window cycling (SelectNextWindow); inline
        // code uses cmd-e on macOS and keeps ctrl-` elsewhere.
        default_keys: &["cmd-e", "ctrl-`"],
        context: BLOCK_CONTEXT,
    },
    ShortcutDefinition {
        command: ShortcutCommand::IndentBlock,
        id: "indent_block",
        category: ShortcutCategory::Block,
        default_keys: &["tab"],
        context: BLOCK_CONTEXT,
    },
    ShortcutDefinition {
        command: ShortcutCommand::OutdentBlock,
        id: "outdent_block",
        category: ShortcutCategory::Block,
        default_keys: &["shift-tab"],
        context: BLOCK_CONTEXT,
    },
    ShortcutDefinition {
        command: ShortcutCommand::ExitCodeBlock,
        id: "exit_code_block",
        category: ShortcutCategory::Block,
        default_keys: &["cmd-enter", "ctrl-enter"],
        context: BLOCK_CONTEXT,
    },
    ShortcutDefinition {
        command: ShortcutCommand::SaveDocument,
        id: "save_document",
        category: ShortcutCategory::File,
        default_keys: &["cmd-s", "ctrl-s"],
        context: None,
    },
    ShortcutDefinition {
        command: ShortcutCommand::SaveDocumentAs,
        id: "save_document_as",
        category: ShortcutCategory::File,
        default_keys: &["cmd-shift-s", "ctrl-shift-s"],
        context: None,
    },
    ShortcutDefinition {
        command: ShortcutCommand::NewWindow,
        id: "new_window",
        category: ShortcutCategory::File,
        default_keys: &["cmd-n", "ctrl-n"],
        context: None,
    },
    ShortcutDefinition {
        command: ShortcutCommand::OpenFile,
        id: "open_file",
        category: ShortcutCategory::File,
        default_keys: &["cmd-o", "ctrl-o"],
        context: None,
    },
    ShortcutDefinition {
        command: ShortcutCommand::OpenFolder,
        id: "open_folder",
        category: ShortcutCategory::File,
        default_keys: &["cmd-shift-o", "ctrl-shift-o"],
        context: None,
    },
    ShortcutDefinition {
        command: ShortcutCommand::OpenPreferences,
        id: "open_preferences",
        category: ShortcutCategory::File,
        default_keys: &["cmd-,", "ctrl-,"],
        context: None,
    },
    ShortcutDefinition {
        command: ShortcutCommand::QuitApplication,
        id: "quit_application",
        category: ShortcutCategory::File,
        default_keys: QUIT_APPLICATION_DEFAULT_KEYS,
        context: None,
    },
    ShortcutDefinition {
        command: ShortcutCommand::CloseWindow,
        id: "close_window",
        category: ShortcutCategory::File,
        default_keys: CLOSE_WINDOW_DEFAULT_KEYS,
        context: None,
    },
    ShortcutDefinition {
        command: ShortcutCommand::DismissTransientUi,
        id: "dismiss_transient_ui",
        category: ShortcutCategory::Other,
        default_keys: &["escape"],
        context: None,
    },
    ShortcutDefinition {
        command: ShortcutCommand::ToggleViewMode,
        id: "toggle_view_mode",
        category: ShortcutCategory::Navigation,
        default_keys: &["ctrl-tab", "cmd-tab"],
        context: None,
    },
    ShortcutDefinition {
        command: ShortcutCommand::ToggleWorkspace,
        id: "toggle_workspace",
        category: ShortcutCategory::Navigation,
        default_keys: &["ctrl-w"],
        context: None,
    },
    ShortcutDefinition {
        command: ShortcutCommand::CycleWorkspaceFocus,
        id: "cycle_workspace_focus",
        category: ShortcutCategory::Navigation,
        default_keys: &["ctrl-shift-tab"],
        context: None,
    },
    // Window cycling matches the macOS convention (cmd-` / cmd-shift-`). Global
    // context so it works while editing; handled app-wide, not per block.
    ShortcutDefinition {
        command: ShortcutCommand::SelectNextWindow,
        id: "select_next_window",
        category: ShortcutCategory::Navigation,
        default_keys: &["cmd-`"],
        context: None,
    },
    ShortcutDefinition {
        command: ShortcutCommand::SelectPreviousWindow,
        id: "select_previous_window",
        category: ShortcutCategory::Navigation,
        default_keys: &["cmd-shift-`"],
        context: None,
    },
    // Global so Find works from anywhere, and FindNext/FindPrevious keep
    // cycling matches after a jump moves focus out of the search field.
    ShortcutDefinition {
        command: ShortcutCommand::Find,
        id: "find",
        category: ShortcutCategory::Edit,
        default_keys: &["cmd-f", "ctrl-f"],
        context: None,
    },
    ShortcutDefinition {
        command: ShortcutCommand::FindNext,
        id: "find_next",
        category: ShortcutCategory::Edit,
        default_keys: &["cmd-g", "ctrl-g"],
        context: None,
    },
    ShortcutDefinition {
        command: ShortcutCommand::FindPrevious,
        id: "find_previous",
        category: ShortcutCategory::Edit,
        default_keys: &["cmd-shift-g", "ctrl-shift-g"],
        context: None,
    },
    ShortcutDefinition {
        command: ShortcutCommand::Replace,
        id: "replace",
        category: ShortcutCategory::Edit,
        default_keys: &["cmd-alt-f", "ctrl-h"],
        context: None,
    },
    ShortcutDefinition {
        command: ShortcutCommand::ReplaceAll,
        id: "replace_all",
        category: ShortcutCategory::Edit,
        default_keys: &["cmd-alt-enter", "ctrl-alt-enter"],
        context: None,
    },
];

/// Returns the canonical, ordered shortcut catalog.
pub(crate) fn shortcut_definitions() -> &'static [ShortcutDefinition] {
    SHORTCUT_DEFINITIONS
}

/// Parses and deduplicates keystrokes, rejecting invalid, empty, or IME input.
pub(crate) fn normalize_shortcut_keys(keys: &[String]) -> Option<Vec<String>> {
    let mut seen = BTreeSet::new();
    let mut normalized = Vec::new();
    for key in keys {
        let parsed = Keystroke::parse(key.trim()).ok()?;
        if parsed.is_ime_in_progress() {
            return None;
        }
        let key = parsed.unparse();
        if seen.insert(key.clone()) {
            normalized.push(key);
        }
    }
    (!normalized.is_empty()).then_some(normalized)
}

/// Copies a command's default keystrokes into owned strings for one platform.
fn default_keys_for(definition: ShortcutDefinition, platform: ShortcutPlatform) -> Vec<String> {
    platform_default_keys(definition.command, platform)
        .unwrap_or(definition.default_keys)
        .iter()
        .map(|key| key.to_string())
        .collect()
}

/// Copies a command's default keystrokes into owned strings for the host
/// platform.
fn default_keys(definition: ShortcutDefinition) -> Vec<String> {
    default_keys_for(definition, current_shortcut_platform())
}

/// Returns the primary default keystroke for a command on the host platform.
///
/// Test-only: its callers are test assertions, so the binary build elides it.
#[cfg(test)]
pub(crate) fn default_primary_shortcut_key(command: ShortcutCommand) -> Option<String> {
    default_primary_shortcut_key_for(command, current_shortcut_platform())
}

/// Returns the primary default keystroke for a command on one platform.
///
/// Test-only: its callers are test assertions, so the binary build elides it.
#[cfg(test)]
pub(crate) fn default_primary_shortcut_key_for(
    command: ShortcutCommand,
    platform: ShortcutPlatform,
) -> Option<String> {
    let definition = SHORTCUT_DEFINITIONS
        .iter()
        .find(|definition| definition.command == command)?;
    platform_default_keys(command, platform)
        .or(Some(definition.default_keys))?
        .first()
        .map(|key| key.to_string())
}

/// Legacy preference keys that should feed a modern shortcut definition.
///
/// Select-all used to be represented by separate source/rendered commands. The
/// editor now cycles those behaviors through one action, so old preferences map
/// forward to `select_all` instead of being silently discarded on load.
fn legacy_shortcut_ids(definition: ShortcutDefinition) -> &'static [&'static str] {
    match definition.command {
        ShortcutCommand::SelectAll => LEGACY_SELECT_ALL_IDS,
        _ => &[],
    }
}

/// Normalizes one stored user override.
///
/// A stored empty list is a real "fully unbound" override and normalizes to an
/// empty key list; a missing entry stays `None` so the default keys apply.
/// Stored keys that fail keystroke parsing are dropped, matching the previous
/// fall-back-to-defaults behavior.
fn normalize_stored_shortcut_keys(keys: &[String]) -> Option<Vec<String>> {
    if keys.is_empty() {
        return Some(Vec::new());
    }
    normalize_shortcut_keys(keys)
}

/// Reads a user shortcut override, preferring the current id before aliases.
///
/// The returned list is `Some(vec![])` when the user explicitly unbound the
/// command and `None` when the command has no override at all.
fn configured_shortcut_keys(
    definition: ShortcutDefinition,
    config: &BTreeMap<String, Vec<String>>,
) -> Option<Vec<String>> {
    config
        .get(definition.id)
        .and_then(|keys| normalize_stored_shortcut_keys(keys))
        .or_else(|| {
            legacy_shortcut_ids(definition).iter().find_map(|id| {
                config
                    .get(*id)
                    .and_then(|keys| normalize_stored_shortcut_keys(keys))
            })
        })
}

/// Finds shared keys only when two commands use the same GPUI context.
fn shortcuts_conflict(
    left: ShortcutDefinition,
    left_keys: &[String],
    right: ShortcutDefinition,
    right_keys: &[String],
) -> bool {
    // An explicitly unbound command (empty key list) never conflicts.
    if left_keys.is_empty() || right_keys.is_empty() {
        return false;
    }
    left.context == right.context && left_keys.iter().any(|key| right_keys.contains(key))
}

/// Keeps valid nondefault overrides and drops conflicting custom bindings.
///
/// Legacy select-all ids are mapped to the current id; conflicting overrides
/// revert to defaults until the effective binding set has no conflicts.
pub(crate) fn normalize_shortcut_config(
    config: &BTreeMap<String, Vec<String>>,
) -> BTreeMap<String, Vec<String>> {
    let mut effective: BTreeMap<&'static str, (bool, Vec<String>)> = BTreeMap::new();
    for definition in SHORTCUT_DEFINITIONS {
        let custom = configured_shortcut_keys(*definition, config);
        effective.insert(
            definition.id,
            match custom {
                // Commands with no platform defaults already resolve to an empty
                // key list, so an empty override stays equivalent to them.
                Some(keys) if keys.is_empty() && default_keys(*definition).is_empty() => {
                    (false, Vec::new())
                }
                Some(keys) if keys != default_keys(*definition) => (true, keys),
                _ => (false, default_keys(*definition)),
            },
        );
    }

    loop {
        let mut conflicted = BTreeSet::new();
        for (index, left) in SHORTCUT_DEFINITIONS.iter().enumerate() {
            let (left_custom, left_keys) = effective.get(left.id).expect("known shortcut");
            for right in SHORTCUT_DEFINITIONS.iter().skip(index + 1) {
                let (right_custom, right_keys) = effective.get(right.id).expect("known shortcut");
                if shortcuts_conflict(*left, left_keys, *right, right_keys) {
                    if *left_custom {
                        conflicted.insert(left.id);
                    }
                    if *right_custom {
                        conflicted.insert(right.id);
                    }
                }
            }
        }

        if conflicted.is_empty() {
            break;
        }

        for id in conflicted {
            if let Some(definition) = SHORTCUT_DEFINITIONS
                .iter()
                .find(|definition| definition.id == id)
            {
                effective.insert(definition.id, (false, default_keys(*definition)));
            }
        }
    }

    effective
        .into_iter()
        .filter_map(|(id, (custom, keys))| custom.then_some((id.to_string(), keys)))
        .collect()
}

/// Returns a command's normalized override or its default keystrokes.
pub(crate) fn resolved_shortcut_keys(
    config: &BTreeMap<String, Vec<String>>,
    command: ShortcutCommand,
) -> Vec<String> {
    let normalized = normalize_shortcut_config(config);
    let definition = SHORTCUT_DEFINITIONS
        .iter()
        .find(|definition| definition.command == command)
        .expect("known shortcut command");
    normalized
        .get(definition.id)
        .cloned()
        .unwrap_or_else(|| default_keys(*definition))
}

/// Appends a keystroke to a command's resolved key list.
///
/// Returns the updated override map, or `None` when the keystroke cannot be
/// parsed (invalid or IME in progress). The recorded list keeps the existing
/// resolved keys in order and deduplicates the appended key; when the result
/// matches the platform defaults the override is dropped so the command falls
/// back to its defaults.
pub(crate) fn append_shortcut_key(
    config: &BTreeMap<String, Vec<String>>,
    command: ShortcutCommand,
    key: &str,
) -> Option<BTreeMap<String, Vec<String>>> {
    let definition = SHORTCUT_DEFINITIONS
        .iter()
        .find(|definition| definition.command == command)?;
    let normalized = normalize_shortcut_keys(&[key.to_string()])?;
    let appended = normalized.first()?;

    let mut keys = normalize_shortcut_config(config)
        .get(definition.id)
        .cloned()
        .unwrap_or_else(|| default_keys(*definition));
    if !keys.iter().any(|existing| existing == appended) {
        keys.push(appended.clone());
    }

    let mut updated = config.clone();
    if keys == default_keys(*definition) {
        updated.remove(definition.id);
    } else {
        updated.insert(definition.id.to_string(), keys);
    }
    Some(updated)
}

/// Removes one keystroke, by index, from a command's resolved key list.
///
/// Remaining keys keep their order. Removing the final key stores an explicit
/// empty override so the command stays unbound instead of reverting to its
/// defaults.
pub(crate) fn remove_shortcut_key(
    config: &BTreeMap<String, Vec<String>>,
    command: ShortcutCommand,
    key_index: usize,
) -> BTreeMap<String, Vec<String>> {
    let Some(definition) = SHORTCUT_DEFINITIONS
        .iter()
        .find(|definition| definition.command == command)
    else {
        return config.clone();
    };

    let mut keys = normalize_shortcut_config(config)
        .get(definition.id)
        .cloned()
        .unwrap_or_else(|| default_keys(*definition));
    if key_index < keys.len() {
        keys.remove(key_index);
    }

    let mut updated = config.clone();
    if keys == default_keys(*definition) {
        updated.remove(definition.id);
    } else {
        updated.insert(definition.id.to_string(), keys);
    }
    updated
}

/// Applies Reset to a command as one canonical draft update.
///
/// Reset restores the command's platform defaults, which can collide with
/// keystrokes another command has claimed in its own override. Those reclaimed
/// keystrokes are the only thing taken away from the other command: its
/// remaining custom keys keep their order, and a stored list that is emptied
/// stays as an explicit unbound override so no other keystroke is silently
/// reassigned. The result is canonicalized through [`normalize_shortcut_config`]
/// so default-equal overrides are dropped and no conflicts linger.
///
/// Reading the other commands' *raw* stored overrides (instead of their resolved
/// keys) matters: whole-config normalization silently discards a conflicted
/// override instead of trimming it, so relying on it here would lose keys that
/// only collided on the reclaimed keystroke.
pub(crate) fn reset_shortcut_key(
    config: &BTreeMap<String, Vec<String>>,
    command: ShortcutCommand,
) -> BTreeMap<String, Vec<String>> {
    let mut updated = config.clone();
    let Some(definition) = SHORTCUT_DEFINITIONS
        .iter()
        .find(|definition| definition.command == command)
    else {
        return normalize_shortcut_config(config);
    };

    // Drop the target command's override (and any legacy alias ids) so it falls
    // back to its platform defaults.
    updated.remove(definition.id);
    for alias in legacy_shortcut_ids(*definition) {
        updated.remove(*alias);
    }

    // The keystrokes Reset just claimed back from the user.
    let reclaimed = normalize_shortcut_keys(&default_keys(*definition)).unwrap_or_default();

    if !reclaimed.is_empty() {
        for other in SHORTCUT_DEFINITIONS {
            if other.command == command || other.context != definition.context {
                continue;
            }
            let Some(stored) = configured_shortcut_keys(*other, config) else {
                continue;
            };
            if !stored.iter().any(|key| reclaimed.contains(key)) {
                continue;
            }

            let remaining: Vec<String> = stored
                .into_iter()
                .filter(|key| !reclaimed.contains(key))
                .collect();

            updated.remove(other.id);
            for alias in legacy_shortcut_ids(*other) {
                updated.remove(*alias);
            }
            if remaining == default_keys(*other) {
                // Matches the defaults again: drop the override entirely.
            } else {
                // Includes the explicit empty override when the reclaimed key
                // was the other command's only stored key.
                updated.insert(other.id.to_string(), remaining);
            }
        }
    }

    normalize_shortcut_config(&updated)
}

/// Finds the first command conflicting with valid proposed keys, if any.
pub(crate) fn shortcut_conflict_for(
    command: ShortcutCommand,
    proposed_keys: &[String],
    config: &BTreeMap<String, Vec<String>>,
) -> Option<ShortcutDefinition> {
    let definition = SHORTCUT_DEFINITIONS
        .iter()
        .find(|definition| definition.command == command)?;
    let proposed_keys = normalize_shortcut_keys(proposed_keys)?;
    for other in SHORTCUT_DEFINITIONS
        .iter()
        .filter(|other| other.command != command)
    {
        let other_keys = resolved_shortcut_keys(config, other.command);
        if shortcuts_conflict(*definition, &proposed_keys, *other, &other_keys) {
            return Some(*other);
        }
    }
    None
}

/// Constructs the GPUI key binding for a command and context.
fn key_binding_for(
    command: ShortcutCommand,
    key: &str,
    context: Option<&'static str>,
) -> KeyBinding {
    match command {
        ShortcutCommand::Newline => KeyBinding::new(key, Newline, context),
        ShortcutCommand::DeleteBack => KeyBinding::new(key, DeleteBack, context),
        ShortcutCommand::Delete => KeyBinding::new(key, Delete, context),
        ShortcutCommand::WordDeleteBack => KeyBinding::new(key, WordDeleteBack, context),
        ShortcutCommand::WordDeleteForward => KeyBinding::new(key, WordDeleteForward, context),
        ShortcutCommand::DeleteToLineStart => {
            KeyBinding::new(key, DeleteToLineStart, context)
        }
        ShortcutCommand::DeleteToLineEnd => {
            KeyBinding::new(key, DeleteToLineEnd, context)
        }
        ShortcutCommand::FocusPrev => KeyBinding::new(key, FocusPrev, context),
        ShortcutCommand::FocusNext => KeyBinding::new(key, FocusNext, context),
        ShortcutCommand::MoveLeft => KeyBinding::new(key, MoveLeft, context),
        ShortcutCommand::MoveRight => KeyBinding::new(key, MoveRight, context),
        ShortcutCommand::WordMoveLeft => KeyBinding::new(key, WordMoveLeft, context),
        ShortcutCommand::WordMoveRight => KeyBinding::new(key, WordMoveRight, context),
        ShortcutCommand::Home => KeyBinding::new(key, Home, context),
        ShortcutCommand::End => KeyBinding::new(key, End, context),
        ShortcutCommand::BlockUp => KeyBinding::new(key, BlockUp, context),
        ShortcutCommand::BlockDown => KeyBinding::new(key, BlockDown, context),
        ShortcutCommand::PageUp => KeyBinding::new(key, PageUp, context),
        ShortcutCommand::PageDown => KeyBinding::new(key, PageDown, context),
        ShortcutCommand::JumpToTop => KeyBinding::new(key, JumpToTop, context),
        ShortcutCommand::JumpToBottom => KeyBinding::new(key, JumpToBottom, context),
        ShortcutCommand::SelectLeft => KeyBinding::new(key, SelectLeft, context),
        ShortcutCommand::SelectRight => KeyBinding::new(key, SelectRight, context),
        ShortcutCommand::WordSelectLeft => KeyBinding::new(key, WordSelectLeft, context),
        ShortcutCommand::WordSelectRight => KeyBinding::new(key, WordSelectRight, context),
        ShortcutCommand::SelectHome => KeyBinding::new(key, SelectHome, context),
        ShortcutCommand::SelectEnd => KeyBinding::new(key, SelectEnd, context),
        ShortcutCommand::SelectUp => KeyBinding::new(key, SelectUp, context),
        ShortcutCommand::SelectDown => KeyBinding::new(key, SelectDown, context),
        ShortcutCommand::SelectPageUp => KeyBinding::new(key, SelectPageUp, context),
        ShortcutCommand::SelectPageDown => KeyBinding::new(key, SelectPageDown, context),
        ShortcutCommand::SelectBlockUp => KeyBinding::new(key, SelectBlockUp, context),
        ShortcutCommand::SelectBlockDown => KeyBinding::new(key, SelectBlockDown, context),
        ShortcutCommand::SelectDocumentStart => {
            KeyBinding::new(key, SelectDocumentStart, context)
        }
        ShortcutCommand::SelectDocumentEnd => {
            KeyBinding::new(key, SelectDocumentEnd, context)
        }
        ShortcutCommand::SelectAll => KeyBinding::new(key, SelectAll, context),
        ShortcutCommand::Copy => KeyBinding::new(key, Copy, context),
        ShortcutCommand::Cut => KeyBinding::new(key, Cut, context),
        ShortcutCommand::Paste => KeyBinding::new(key, Paste, context),
        ShortcutCommand::Undo => KeyBinding::new(key, Undo, context),
        ShortcutCommand::Redo => KeyBinding::new(key, Redo, context),
        ShortcutCommand::BoldSelection => KeyBinding::new(key, BoldSelection, context),
        ShortcutCommand::ItalicSelection => KeyBinding::new(key, ItalicSelection, context),
        ShortcutCommand::UnderlineSelection => KeyBinding::new(key, UnderlineSelection, context),
        ShortcutCommand::CodeSelection => KeyBinding::new(key, CodeSelection, context),
        ShortcutCommand::IndentBlock => KeyBinding::new(key, IndentBlock, context),
        ShortcutCommand::OutdentBlock => KeyBinding::new(key, OutdentBlock, context),
        ShortcutCommand::ExitCodeBlock => KeyBinding::new(key, ExitCodeBlock, context),
        ShortcutCommand::SaveDocument => KeyBinding::new(key, SaveDocument, context),
        ShortcutCommand::SaveDocumentAs => KeyBinding::new(key, SaveDocumentAs, context),
        ShortcutCommand::NewWindow => KeyBinding::new(key, NewWindow, context),
        ShortcutCommand::OpenFile => KeyBinding::new(key, OpenFile, context),
        ShortcutCommand::OpenFolder => KeyBinding::new(key, OpenFolder, context),
        ShortcutCommand::OpenPreferences => KeyBinding::new(key, OpenPreferences, context),
        ShortcutCommand::QuitApplication => KeyBinding::new(key, QuitApplication, context),
        ShortcutCommand::CloseWindow => KeyBinding::new(key, CloseWindow, context),
        ShortcutCommand::DismissTransientUi => KeyBinding::new(key, DismissTransientUi, context),
        ShortcutCommand::ToggleViewMode => KeyBinding::new(key, ToggleViewMode, context),
        ShortcutCommand::ToggleWorkspace => KeyBinding::new(key, ToggleWorkspace, context),
        ShortcutCommand::CycleWorkspaceFocus => {
            KeyBinding::new(key, CycleWorkspaceFocus, context)
        }
        ShortcutCommand::SelectNextWindow => KeyBinding::new(key, SelectNextWindow, context),
        ShortcutCommand::SelectPreviousWindow => {
            KeyBinding::new(key, SelectPreviousWindow, context)
        }
        ShortcutCommand::Find => KeyBinding::new(key, Find, context),
        ShortcutCommand::FindNext => KeyBinding::new(key, FindNext, context),
        ShortcutCommand::FindPrevious => KeyBinding::new(key, FindPrevious, context),
        ShortcutCommand::Replace => KeyBinding::new(key, Replace, context),
        ShortcutCommand::ReplaceAll => KeyBinding::new(key, ReplaceAll, context),
    }
}

/// Builds GPUI bindings from normalized custom keys and defaults.
pub(crate) fn resolved_keybindings(config: &BTreeMap<String, Vec<String>>) -> Vec<KeyBinding> {
    let normalized = normalize_shortcut_config(config);
    let mut bindings = Vec::new();
    for definition in SHORTCUT_DEFINITIONS {
        let keys = normalized
            .get(definition.id)
            .cloned()
            .unwrap_or_else(|| default_keys(*definition));
        // Commands whose resolved key list is empty (explicitly unbound) get no
        // GPUI key bindings at all.
        bindings.extend(
            keys.iter()
                .map(|key| key_binding_for(definition.command, key, definition.context)),
        );
    }
    bindings
}

/// Installs the resolved shortcut set in GPUI.
pub(crate) fn install_keybindings(cx: &mut App, config: &BTreeMap<String, Vec<String>>) {
    cx.bind_keys(resolved_keybindings(config));
}

/// Register key bindings for the block editor.
#[allow(dead_code)]
pub fn init(cx: &mut App) {
    install_keybindings(cx, &BTreeMap::new());
}

/// Initializes action bindings with the supplied shortcut preferences.
pub(crate) fn init_with_keybindings(cx: &mut App, config: &BTreeMap<String, Vec<String>>) {
    install_keybindings(cx, config);
}

#[cfg(test)]
mod tests {
    use super::{
        SaveDocument, ShortcutCategory, ShortcutCommand, ShortcutPlatform, append_shortcut_key,
        current_shortcut_platform, default_keys_for, default_primary_shortcut_key_for,
        normalize_shortcut_config, platform_default_keys, remove_shortcut_key,
        resolved_keybindings, resolved_shortcut_keys, shortcut_conflict_for,
        shortcut_definitions,
    };
    use gpui::KeyBinding;
    use std::collections::{BTreeMap, BTreeSet};

    /// Returns whether a GPUI key binding invokes the concrete `SaveDocument`
    /// action.
    ///
    /// `Action::name()` reports the Rust type name (`"SaveDocument"`) while the
    /// persisted config id is the snake_case `"save_document"`, so comparing the
    /// two never detects a real binding. `Action::partial_eq` compares the
    /// concrete action type and is what the keymap itself uses to route keys.
    fn binds_save_document(binding: &KeyBinding) -> bool {
        binding.action().partial_eq(&SaveDocument)
    }

    #[test]
    fn custom_shortcut_replaces_command_defaults() {
        let mut config = BTreeMap::new();
        config.insert("save_document".to_string(), vec!["ctrl-alt-s".to_string()]);

        assert_eq!(
            resolved_shortcut_keys(&config, ShortcutCommand::SaveDocument),
            vec!["ctrl-alt-s".to_string()]
        );
    }

    #[test]
    fn toggle_view_mode_has_default_shortcuts() {
        assert_eq!(
            resolved_shortcut_keys(&BTreeMap::new(), ShortcutCommand::ToggleViewMode),
            vec!["ctrl-tab".to_string(), "cmd-tab".to_string()]
        );
    }

    #[test]
    fn toggle_workspace_has_default_shortcuts() {
        assert_eq!(
            resolved_shortcut_keys(&BTreeMap::new(), ShortcutCommand::ToggleWorkspace),
            vec!["ctrl-w".to_string()]
        );
    }

    #[test]
    fn cycle_workspace_focus_shortcut_is_configurable() {
        assert_eq!(
            resolved_shortcut_keys(&BTreeMap::new(), ShortcutCommand::CycleWorkspaceFocus),
            vec!["ctrl-shift-tab".to_string()]
        );

        let mut config = BTreeMap::new();
        config.insert(
            "cycle_workspace_focus".to_string(),
            vec!["alt-1".to_string()],
        );
        assert_eq!(
            resolved_shortcut_keys(&config, ShortcutCommand::CycleWorkspaceFocus),
            vec!["alt-1".to_string()]
        );
    }

    #[test]
    fn window_cycling_uses_macos_convention_keys() {
        assert_eq!(
            resolved_shortcut_keys(&BTreeMap::new(), ShortcutCommand::SelectNextWindow),
            vec!["cmd-`".to_string()]
        );
        assert_eq!(
            resolved_shortcut_keys(&BTreeMap::new(), ShortcutCommand::SelectPreviousWindow),
            vec!["cmd-shift-`".to_string()]
        );
    }

    #[test]
    fn code_selection_yields_cmd_backtick_to_window_cycling() {
        // cmd-` now cycles windows, so inline code uses cmd-e (keeping ctrl-`),
        // and it must not conflict with the window-cycling default.
        assert_eq!(
            resolved_shortcut_keys(&BTreeMap::new(), ShortcutCommand::CodeSelection),
            vec!["cmd-e".to_string(), "ctrl-`".to_string()]
        );
        assert!(
            shortcut_conflict_for(
                ShortcutCommand::SelectNextWindow,
                &["cmd-`".to_string()],
                &BTreeMap::new()
            )
            .is_none()
        );
    }

    #[test]
    fn select_all_has_default_shortcuts() {
        assert_eq!(
            platform_default_keys(ShortcutCommand::SelectAll, ShortcutPlatform::Macos),
            Some(&["cmd-a"][..])
        );
        assert_eq!(
            platform_default_keys(ShortcutCommand::SelectAll, ShortcutPlatform::Windows),
            Some(&["ctrl-a"][..])
        );
        let host_keys: Vec<String> = platform_default_keys(
            ShortcutCommand::SelectAll,
            current_shortcut_platform(),
        )
        .expect("select-all defaults exist")
        .iter()
        .map(|key| key.to_string())
        .collect();
        assert!(
            shortcut_conflict_for(
                ShortcutCommand::SelectAll,
                &host_keys,
                &BTreeMap::new()
            )
            .is_none()
        );
    }

    #[test]
    fn select_all_shortcut_can_be_customized() {
        let mut config = BTreeMap::new();
        config.insert("select_all".to_string(), vec!["ctrl-shift-a".to_string()]);

        assert_eq!(
            resolved_shortcut_keys(&config, ShortcutCommand::SelectAll),
            vec!["ctrl-shift-a".to_string()]
        );
    }

    #[test]
    fn legacy_split_select_all_shortcut_config_maps_to_unified_command() {
        let mut config = BTreeMap::new();
        config.insert(
            "select_all_source_text".to_string(),
            vec!["ctrl-shift-a".to_string()],
        );

        assert_eq!(
            resolved_shortcut_keys(&config, ShortcutCommand::SelectAll),
            vec!["ctrl-shift-a".to_string()]
        );

        let normalized = normalize_shortcut_config(&config);
        assert_eq!(
            normalized.get("select_all"),
            Some(&vec!["ctrl-shift-a".to_string()])
        );
        assert!(!normalized.contains_key("select_all_source_text"));
        assert!(!normalized.contains_key("select_focused_block_text_rendered"));

        config.clear();
        config.insert(
            "select_focused_block_text_rendered".to_string(),
            vec!["ctrl-alt-shift-a".to_string()],
        );

        assert_eq!(
            resolved_shortcut_keys(&config, ShortcutCommand::SelectAll),
            vec!["ctrl-alt-shift-a".to_string()]
        );

        let normalized = normalize_shortcut_config(&config);
        assert_eq!(
            normalized.get("select_all"),
            Some(&vec!["ctrl-alt-shift-a".to_string()])
        );
        assert!(!normalized.contains_key("select_all_source_text"));
        assert!(!normalized.contains_key("select_focused_block_text_rendered"));
    }

    #[test]
    fn close_and_quit_defaults_are_platform_specific() {
        #[cfg(target_os = "macos")]
        {
            assert_eq!(
                resolved_shortcut_keys(&BTreeMap::new(), ShortcutCommand::CloseWindow),
                vec!["cmd-w".to_string()]
            );
            assert_eq!(
                resolved_shortcut_keys(&BTreeMap::new(), ShortcutCommand::QuitApplication),
                vec!["cmd-q".to_string()]
            );
        }

        #[cfg(not(target_os = "macos"))]
        {
            assert_eq!(
                resolved_shortcut_keys(&BTreeMap::new(), ShortcutCommand::CloseWindow),
                vec!["ctrl-q".to_string()]
            );
            assert!(
                resolved_shortcut_keys(&BTreeMap::new(), ShortcutCommand::QuitApplication)
                    .is_empty()
            );
        }
    }

    #[test]
    fn word_and_block_shortcuts_have_ctrl_and_alt_defaults() {
        assert_eq!(
            platform_default_keys(ShortcutCommand::WordMoveLeft, ShortcutPlatform::Macos),
            Some(&["alt-left"][..])
        );
        assert_eq!(
            platform_default_keys(ShortcutCommand::WordMoveLeft, ShortcutPlatform::Windows),
            Some(&["ctrl-left"][..])
        );
        assert_eq!(
            platform_default_keys(ShortcutCommand::WordDeleteBack, ShortcutPlatform::Macos),
            Some(&["alt-backspace"][..])
        );
        assert_eq!(
            platform_default_keys(
                ShortcutCommand::WordDeleteBack,
                ShortcutPlatform::Windows
            ),
            Some(&["ctrl-backspace"][..])
        );
        assert_eq!(
            platform_default_keys(ShortcutCommand::BlockUp, ShortcutPlatform::Macos),
            Some(&["alt-up"][..])
        );
        assert_eq!(
            platform_default_keys(ShortcutCommand::BlockUp, ShortcutPlatform::Windows),
            Some(&["ctrl-up"][..])
        );
        assert_eq!(
            platform_default_keys(
                ShortcutCommand::WordSelectRight,
                ShortcutPlatform::Macos
            ),
            Some(&["alt-shift-right"][..])
        );
        assert_eq!(
            platform_default_keys(
                ShortcutCommand::WordSelectRight,
                ShortcutPlatform::Windows
            ),
            Some(&["ctrl-shift-right"][..])
        );
        // default_keys_for maps the platform table into owned strings.
        let definition = *shortcut_definitions()
            .iter()
            .find(|candidate| candidate.command == ShortcutCommand::BlockUp)
            .expect("known shortcut command");
        assert_eq!(
            default_keys_for(definition, ShortcutPlatform::Macos),
            vec!["alt-up".to_string()]
        );
        assert_eq!(
            default_keys_for(definition, ShortcutPlatform::Windows),
            vec!["ctrl-up".to_string()]
        );
    }

    #[test]
    fn page_navigation_shortcuts_have_defaults() {
        assert_eq!(
            resolved_shortcut_keys(&BTreeMap::new(), ShortcutCommand::PageUp),
            vec!["pageup".to_string()]
        );
        assert_eq!(
            resolved_shortcut_keys(&BTreeMap::new(), ShortcutCommand::PageDown),
            vec!["pagedown".to_string()]
        );
        assert_eq!(
            resolved_shortcut_keys(&BTreeMap::new(), ShortcutCommand::SelectPageUp),
            vec!["shift-pageup".to_string()]
        );
        assert_eq!(
            resolved_shortcut_keys(&BTreeMap::new(), ShortcutCommand::SelectPageDown),
            vec!["shift-pagedown".to_string()]
        );
        assert_eq!(
            platform_default_keys(ShortcutCommand::JumpToTop, ShortcutPlatform::Macos),
            Some(&["cmd-up"][..])
        );
        assert_eq!(
            platform_default_keys(ShortcutCommand::JumpToTop, ShortcutPlatform::Windows),
            Some(&["ctrl-home"][..])
        );
        assert_eq!(
            platform_default_keys(ShortcutCommand::JumpToBottom, ShortcutPlatform::Macos),
            Some(&["cmd-down"][..])
        );
        assert_eq!(
            platform_default_keys(ShortcutCommand::JumpToBottom, ShortcutPlatform::Windows),
            Some(&["ctrl-end"][..])
        );
        // The host-resolved defaults match the platform table exactly.
        let definition = *shortcut_definitions()
            .iter()
            .find(|candidate| candidate.command == ShortcutCommand::JumpToTop)
            .expect("known shortcut command");
        let platform = current_shortcut_platform();
        assert_eq!(
            default_keys_for(definition, platform),
            platform_default_keys(ShortcutCommand::JumpToTop, platform)
                .expect("jump-to-top defaults")
                .iter()
                .map(|key| key.to_string())
                .collect::<Vec<String>>()
        );
    }

    #[test]
    fn select_block_defaults_differ_by_platform() {
        assert_eq!(
            platform_default_keys(ShortcutCommand::SelectBlockUp, ShortcutPlatform::Macos),
            Some(&["alt-shift-up"][..])
        );
        assert_eq!(
            platform_default_keys(
                ShortcutCommand::SelectBlockUp,
                ShortcutPlatform::Windows
            ),
            Some(&["ctrl-shift-up"][..])
        );
        assert_eq!(
            platform_default_keys(
                ShortcutCommand::SelectBlockDown,
                ShortcutPlatform::Macos
            ),
            Some(&["alt-shift-down"][..])
        );
        assert_eq!(
            platform_default_keys(
                ShortcutCommand::SelectBlockDown,
                ShortcutPlatform::Windows
            ),
            Some(&["ctrl-shift-down"][..])
        );
    }

    #[test]
    fn select_document_defaults_differ_by_platform() {
        assert_eq!(
            platform_default_keys(
                ShortcutCommand::SelectDocumentStart,
                ShortcutPlatform::Macos
            ),
            Some(&["cmd-shift-up"][..])
        );
        assert_eq!(
            platform_default_keys(
                ShortcutCommand::SelectDocumentStart,
                ShortcutPlatform::Windows
            ),
            Some(&["ctrl-shift-home"][..])
        );
        assert_eq!(
            platform_default_keys(
                ShortcutCommand::SelectDocumentEnd,
                ShortcutPlatform::Macos
            ),
            Some(&["cmd-shift-down"][..])
        );
        assert_eq!(
            platform_default_keys(
                ShortcutCommand::SelectDocumentEnd,
                ShortcutPlatform::Windows
            ),
            Some(&["ctrl-shift-end"][..])
        );
    }

    #[test]
    fn delete_to_line_defaults_are_macos_only() {
        assert_eq!(
            platform_default_keys(
                ShortcutCommand::DeleteToLineStart,
                ShortcutPlatform::Macos
            ),
            Some(&["cmd-delete"][..])
        );
        assert_eq!(
            platform_default_keys(
                ShortcutCommand::DeleteToLineEnd,
                ShortcutPlatform::Macos
            ),
            Some(&["ctrl-k"][..])
        );
        let windows_start = platform_default_keys(
            ShortcutCommand::DeleteToLineStart,
            ShortcutPlatform::Windows,
        )
        .expect("delete-to-line-start keeps a Windows entry");
        assert!(windows_start.is_empty());
        let windows_end = platform_default_keys(
            ShortcutCommand::DeleteToLineEnd,
            ShortcutPlatform::Windows,
        )
        .expect("delete-to-line-end keeps a Windows entry");
        assert!(windows_end.is_empty());
    }

    #[test]
    fn new_commands_have_preferences_labels() {
        let strings = crate::i18n::I18nStrings::en_us();
        assert_eq!(strings.preferences_shortcut_select_block_up, "Select Block Up");
        assert_eq!(
            strings.preferences_shortcut_select_block_down,
            "Select Block Down"
        );
        assert_eq!(
            strings.preferences_shortcut_select_document_start,
            "Select to Document Start"
        );
        assert_eq!(
            strings.preferences_shortcut_select_document_end,
            "Select to Document End"
        );
        assert_eq!(
            strings.preferences_shortcut_delete_to_line_start,
            "Delete to Line Start"
        );
        assert_eq!(
            strings.preferences_shortcut_delete_to_line_end,
            "Delete to Line End"
        );
    }

    #[test]
    fn resolved_defaults_match_current_platform() {
        let expected = match current_shortcut_platform() {
            ShortcutPlatform::Macos => vec!["cmd-a".to_string()],
            ShortcutPlatform::Windows => vec!["ctrl-a".to_string()],
        };
        assert_eq!(
            resolved_shortcut_keys(&BTreeMap::new(), ShortcutCommand::SelectAll),
            expected
        );
        assert_eq!(
            default_primary_shortcut_key_for(ShortcutCommand::SelectAll, ShortcutPlatform::Macos),
            Some("cmd-a".to_string())
        );
        assert_eq!(
            default_primary_shortcut_key_for(
                ShortcutCommand::SelectAll,
                ShortcutPlatform::Windows
            ),
            Some("ctrl-a".to_string())
        );
    }

    #[test]
    fn divergent_commands_define_distinct_keys_per_platform() {
        const DIVERGENT_COMMANDS: &[ShortcutCommand] = &[
            ShortcutCommand::WordMoveLeft,
            ShortcutCommand::WordMoveRight,
            ShortcutCommand::WordSelectLeft,
            ShortcutCommand::WordSelectRight,
            ShortcutCommand::WordDeleteBack,
            ShortcutCommand::WordDeleteForward,
            ShortcutCommand::Home,
            ShortcutCommand::End,
            ShortcutCommand::SelectHome,
            ShortcutCommand::SelectEnd,
            ShortcutCommand::BlockUp,
            ShortcutCommand::BlockDown,
            ShortcutCommand::JumpToTop,
            ShortcutCommand::JumpToBottom,
            ShortcutCommand::SelectAll,
            ShortcutCommand::Delete,
        ];
        for command in DIVERGENT_COMMANDS {
            let macos = platform_default_keys(*command, ShortcutPlatform::Macos);
            let windows = platform_default_keys(*command, ShortcutPlatform::Windows);
            assert!(
                macos.is_some(),
                "{command:?} lacks macOS defaults"
            );
            assert!(
                windows.is_some(),
                "{command:?} lacks Windows defaults"
            );
            assert_ne!(
                macos,
                windows,
                "{command:?} keys are identical across platforms"
            );
        }
    }

    #[test]
    fn macos_defaults_keep_physical_home_end_keys_bound() {
        // Regression guard for "pressing the home or end keys now have no
        // effect": macOS defaults must keep the physical keys bound alongside
        // the cmd-conventional primaries, which stay first so preference labels
        // and default_primary_shortcut_key_for keep showing cmd-left etc.
        assert_eq!(
            platform_default_keys(ShortcutCommand::Home, ShortcutPlatform::Macos),
            Some(&["cmd-left", "ctrl-a", "home"][..])
        );
        assert_eq!(
            platform_default_keys(ShortcutCommand::End, ShortcutPlatform::Macos),
            Some(&["cmd-right", "ctrl-e", "end"][..])
        );
        assert_eq!(
            platform_default_keys(ShortcutCommand::SelectHome, ShortcutPlatform::Macos),
            Some(&["cmd-shift-left", "shift-home"][..])
        );
        assert_eq!(
            platform_default_keys(ShortcutCommand::SelectEnd, ShortcutPlatform::Macos),
            Some(&["cmd-shift-right", "shift-end"][..])
        );
        assert_eq!(
            default_primary_shortcut_key_for(ShortcutCommand::Home, ShortcutPlatform::Macos),
            Some("cmd-left".to_string())
        );
        assert_eq!(
            default_primary_shortcut_key_for(ShortcutCommand::End, ShortcutPlatform::Macos),
            Some("cmd-right".to_string())
        );
        assert_eq!(
            default_primary_shortcut_key_for(
                ShortcutCommand::SelectHome,
                ShortcutPlatform::Macos
            ),
            Some("cmd-shift-left".to_string())
        );
        assert_eq!(
            default_primary_shortcut_key_for(
                ShortcutCommand::SelectEnd,
                ShortcutPlatform::Macos
            ),
            Some("cmd-shift-right".to_string())
        );
        // Windows defaults are unchanged: the physical keys are primary there.
        assert_eq!(
            platform_default_keys(ShortcutCommand::Home, ShortcutPlatform::Windows),
            Some(&["home"][..])
        );
        assert_eq!(
            platform_default_keys(ShortcutCommand::End, ShortcutPlatform::Windows),
            Some(&["end"][..])
        );
        assert_eq!(
            platform_default_keys(ShortcutCommand::SelectHome, ShortcutPlatform::Windows),
            Some(&["shift-home"][..])
        );
        assert_eq!(
            platform_default_keys(ShortcutCommand::SelectEnd, ShortcutPlatform::Windows),
            Some(&["shift-end"][..])
        );
        // Keymap level: with no user overrides, the resolved defaults (the set
        // install_keybindings binds) keep the physical keys on the host
        // platform; on macOS the cmd-conventional primaries stay alongside.
        let resolved_home = resolved_shortcut_keys(&BTreeMap::new(), ShortcutCommand::Home);
        assert!(
            resolved_home.contains(&"home".to_string()),
            "resolved Home defaults lost the physical home key: {resolved_home:?}"
        );
        let resolved_end = resolved_shortcut_keys(&BTreeMap::new(), ShortcutCommand::End);
        assert!(
            resolved_end.contains(&"end".to_string()),
            "resolved End defaults lost the physical end key: {resolved_end:?}"
        );
        if current_shortcut_platform() == ShortcutPlatform::Macos {
            assert!(resolved_home.contains(&"cmd-left".to_string()));
            assert!(resolved_end.contains(&"cmd-right".to_string()));
        }
    }

    #[test]
    fn open_preferences_uses_cmd_comma_default() {
        assert_eq!(
            resolved_shortcut_keys(&BTreeMap::new(), ShortcutCommand::OpenPreferences),
            vec!["cmd-,".to_string(), "ctrl-,".to_string()]
        );
    }

    #[test]
    fn shortcut_key_model_append_extends_default_list() {
        let defaults = resolved_shortcut_keys(&BTreeMap::new(), ShortcutCommand::SaveDocument);
        let updated =
            append_shortcut_key(&BTreeMap::new(), ShortcutCommand::SaveDocument, "ctrl-alt-s")
                .expect("valid keystroke appends");

        let mut expected = defaults.clone();
        expected.push("ctrl-alt-s".to_string());
        assert_eq!(
            resolved_shortcut_keys(&updated, ShortcutCommand::SaveDocument),
            expected
        );
        assert_eq!(
            normalize_shortcut_config(&updated).get("save_document"),
            Some(&expected)
        );
    }

    #[test]
    fn shortcut_key_model_append_deduplicates_existing_key() {
        // Appending a key the command already resolves to keeps a single copy.
        let mut config = BTreeMap::new();
        config.insert(
            "save_document".to_string(),
            vec![
                "ctrl-alt-s".to_string(),
                "ctrl-alt-shift-s".to_string(),
            ],
        );
        let updated = append_shortcut_key(&config, ShortcutCommand::SaveDocument, "ctrl-alt-s")
            .expect("duplicate of an existing key stays valid");

        assert_eq!(
            updated.get("save_document"),
            Some(&vec![
                "ctrl-alt-s".to_string(),
                "ctrl-alt-shift-s".to_string(),
            ])
        );
        assert_eq!(
            resolved_shortcut_keys(&updated, ShortcutCommand::SaveDocument),
            vec![
                "ctrl-alt-s".to_string(),
                "ctrl-alt-shift-s".to_string(),
            ]
        );
        assert_eq!(
            normalize_shortcut_config(&updated).get("save_document"),
            Some(&vec![
                "ctrl-alt-s".to_string(),
                "ctrl-alt-shift-s".to_string(),
            ])
        );
    }

    #[test]
    fn shortcut_key_model_append_reaching_defaults_clears_override() {
        // A recorded list equal to the defaults is not stored as an override;
        // editing it records the remaining keys in order.
        let defaults = resolved_shortcut_keys(&BTreeMap::new(), ShortcutCommand::SaveDocument);
        let mut config = BTreeMap::new();
        config.insert("save_document".to_string(), defaults.clone());
        let cleared = remove_shortcut_key(&config, ShortcutCommand::SaveDocument, 0);
        assert_eq!(
            cleared.get("save_document"),
            Some(&defaults[1..].to_vec())
        );
        // Removing every recorded key leaves an explicit unbound override.
        let unbound = remove_shortcut_key(&cleared, ShortcutCommand::SaveDocument, 0);
        assert_eq!(unbound.get("save_document"), Some(&Vec::<String>::new()));
        assert!(resolved_shortcut_keys(&unbound, ShortcutCommand::SaveDocument).is_empty());

        // A recorded list that already differs from the defaults keeps the
        // appended key in order instead of collapsing onto the defaults.
        let mut partial = BTreeMap::new();
        let default_list =
            resolved_shortcut_keys(&BTreeMap::new(), ShortcutCommand::OpenPreferences);
        assert!(default_list.len() > 1, "open-preferences has two defaults");
        partial.insert(
            "open_preferences".to_string(),
            default_list[..default_list.len() - 1].to_vec(),
        );
        let still_custom =
            append_shortcut_key(&partial, ShortcutCommand::OpenPreferences, "ctrl-alt-p")
                .expect("valid keystroke appends");
        assert_eq!(
            still_custom.get("open_preferences"),
            Some(&vec![default_list[0].clone(), "ctrl-alt-p".to_string()])
        );

        // Starting from a recorded list, appending a key that completes the
        // platform defaults drops the override again.
        partial.clear();
        partial.insert("open_preferences".to_string(), default_list[1..].to_vec());
        let restored = append_shortcut_key(
            &partial,
            ShortcutCommand::OpenPreferences,
            &default_list[0],
        )
        .expect("valid keystroke appends");
        assert_eq!(
            restored.get("open_preferences"),
            Some(&vec![
                default_list[1].clone(),
                default_list[0].clone(),
            ])
        );

        // A single-default command that is rebound exactly to its defaults has
        // the override removed entirely.
        let mut single = BTreeMap::new();
        single.insert("select_all".to_string(), Vec::new());
        let select_all_defaults =
            resolved_shortcut_keys(&BTreeMap::new(), ShortcutCommand::SelectAll);
        assert_eq!(select_all_defaults.len(), 1, "select-all has one host default");
        let rebound =
            append_shortcut_key(&single, ShortcutCommand::SelectAll, &select_all_defaults[0])
                .expect("valid keystroke appends");
        assert!(!rebound.contains_key("select_all"));
        assert_eq!(
            resolved_shortcut_keys(&rebound, ShortcutCommand::SelectAll),
            select_all_defaults
        );
    }

    #[test]
    fn shortcut_key_model_append_rejects_invalid_and_ime_keys() {
        assert!(
            append_shortcut_key(&BTreeMap::new(), ShortcutCommand::SaveDocument, "").is_none()
        );
        assert!(
            append_shortcut_key(&BTreeMap::new(), ShortcutCommand::SaveDocument, "not-a-key")
                .is_none()
        );
        assert!(
            append_shortcut_key(&BTreeMap::new(), ShortcutCommand::SaveDocument, "ime-compose")
                .is_none()
        );
    }

    #[test]
    fn shortcut_key_model_remove_middle_key_keeps_order() {
        let mut config = BTreeMap::new();
        config.insert(
            "save_document".to_string(),
            vec![
                "ctrl-alt-s".to_string(),
                "ctrl-alt-shift-s".to_string(),
                "ctrl-alt-u".to_string(),
            ],
        );

        let updated = remove_shortcut_key(&config, ShortcutCommand::SaveDocument, 1);
        assert_eq!(
            updated.get("save_document"),
            Some(&vec!["ctrl-alt-s".to_string(), "ctrl-alt-u".to_string()])
        );
        assert_eq!(
            resolved_shortcut_keys(&updated, ShortcutCommand::SaveDocument),
            vec!["ctrl-alt-s".to_string(), "ctrl-alt-u".to_string()]
        );
    }

    #[test]
    fn shortcut_key_model_remove_last_key_stores_unbound_override() {
        let mut config = BTreeMap::new();
        config.insert("save_document".to_string(), vec!["ctrl-alt-s".to_string()]);

        let updated = remove_shortcut_key(&config, ShortcutCommand::SaveDocument, 0);
        assert_eq!(updated.get("save_document"), Some(&Vec::<String>::new()));

        let normalized = normalize_shortcut_config(&updated);
        assert_eq!(
            normalized.get("save_document"),
            Some(&Vec::<String>::new())
        );
        assert!(resolved_shortcut_keys(&updated, ShortcutCommand::SaveDocument).is_empty());
        assert!(
            !resolved_keybindings(&updated)
                .iter()
                .any(binds_save_document),
            "an explicitly unbound command must not get any SaveDocument key binding"
        );

        // Positive control: the same predicate must detect SaveDocument in the
        // default binding set, otherwise the assertion above is vacuous.
        let defaults = resolved_keybindings(&BTreeMap::new());
        assert!(
            defaults.iter().any(binds_save_document),
            "the SaveDocument predicate must detect the default SaveDocument binding"
        );
    }

    #[test]
    fn shortcut_key_model_remove_last_default_key_unbinds_command() {
        let defaults = resolved_shortcut_keys(&BTreeMap::new(), ShortcutCommand::SelectAll);
        let mut config = BTreeMap::new();
        for _ in 0..defaults.len() {
            config = remove_shortcut_key(&config, ShortcutCommand::SelectAll, 0);
        }

        assert_eq!(config.get("select_all"), Some(&Vec::<String>::new()));
        assert!(
            resolved_shortcut_keys(&config, ShortcutCommand::SelectAll).is_empty(),
            "removing every default key leaves the command unbound"
        );
        assert_eq!(
            normalize_shortcut_config(&config).get("select_all"),
            Some(&Vec::<String>::new())
        );
    }

    #[test]
    fn shortcut_key_model_unbound_command_does_not_conflict() {
        let mut config = BTreeMap::new();
        config.insert("copy".to_string(), Vec::new());

        // Copy is unbound, so binding its default keys to another command is fine.
        assert!(
            shortcut_conflict_for(
                ShortcutCommand::Cut,
                &["cmd-c".to_string()],
                &config
            )
            .is_none()
        );

        // ... and the unbound override survives normalization intact.
        let normalized = normalize_shortcut_config(&config);
        assert_eq!(normalized.get("copy"), Some(&Vec::<String>::new()));
        assert!(resolved_shortcut_keys(&config, ShortcutCommand::Copy).is_empty());
    }

    #[test]
    fn shortcut_key_model_legacy_select_all_mapping_still_works() {
        let mut config = BTreeMap::new();
        config.insert(
            "select_all_source_text".to_string(),
            vec!["ctrl-shift-a".to_string()],
        );

        assert_eq!(
            resolved_shortcut_keys(&config, ShortcutCommand::SelectAll),
            vec!["ctrl-shift-a".to_string()]
        );
        let appended = append_shortcut_key(&config, ShortcutCommand::SelectAll, "ctrl-shift-b")
            .expect("valid keystroke appends");
        assert_eq!(
            resolved_shortcut_keys(&appended, ShortcutCommand::SelectAll),
            vec!["ctrl-shift-a".to_string(), "ctrl-shift-b".to_string()]
        );
        let normalized = normalize_shortcut_config(&appended);
        assert!(!normalized.contains_key("select_all_source_text"));
    }

    #[test]
    fn invalid_or_empty_shortcuts_fall_back_to_defaults() {
        let mut config = BTreeMap::new();
        config.insert("save_document".to_string(), vec!["".to_string()]);
        config.insert("open_file".to_string(), vec!["a".to_string()]);

        let normalized = normalize_shortcut_config(&config);
        assert!(!normalized.contains_key("save_document"));
        assert!(!normalized.contains_key("open_file"));
    }

    #[test]
    fn conflicting_custom_shortcut_falls_back_to_default() {
        let mut config = BTreeMap::new();
        config.insert("copy".to_string(), vec!["ctrl-x".to_string()]);

        let normalized = normalize_shortcut_config(&config);
        assert!(!normalized.contains_key("copy"));
        assert_eq!(
            resolved_shortcut_keys(&config, ShortcutCommand::Copy),
            vec!["cmd-c".to_string(), "ctrl-c".to_string()]
        );
    }

    #[test]
    fn detects_shortcut_conflicts_for_preferences_drafts() {
        let conflict = shortcut_conflict_for(
            ShortcutCommand::Copy,
            &["ctrl-x".to_string()],
            &BTreeMap::new(),
        )
        .expect("copy should conflict with cut");

        assert_eq!(conflict.id, "cut");
    }

    /// The find/replace commands are registered globally (no `context`), so a
    /// duplicated default key would silently shadow whichever command was
    /// bound first. The plan asks for a test that guards that registration.
    #[test]
    fn shortcut_definitions_include_replace_commands() {
        let definitions = shortcut_definitions();
        let commands = [
            ShortcutCommand::Find,
            ShortcutCommand::FindNext,
            ShortcutCommand::FindPrevious,
            ShortcutCommand::Replace,
            ShortcutCommand::ReplaceAll,
        ];

        let mut seen_keys: BTreeMap<&str, ShortcutCommand> = BTreeMap::new();
        for command in commands {
            let definition = definitions
                .iter()
                .find(|definition| definition.command == command)
                .unwrap_or_else(|| panic!("{command:?} has no shortcut definition"));

            assert!(
                !definition.default_keys.is_empty(),
                "{command:?} should ship at least one default key"
            );
            assert!(
                definition.category == ShortcutCategory::Edit,
                "{command:?} should live in the Edit category"
            );
            assert!(
                definition.context.is_none(),
                "{command:?} should be global so it works outside block focus"
            );

            for key in definition.default_keys {
                if let Some(previous) = seen_keys.insert(key, command) {
                    panic!("{key} is bound to both {previous:?} and {command:?}");
                }
            }
        }

        let ids: BTreeSet<&str> = definitions.iter().map(|definition| definition.id).collect();
        assert_eq!(
            ids.len(),
            definitions.len(),
            "shortcut definition ids must be unique"
        );
    }
}
