//! Native application menu, app-level actions, and window close routing.
//!
//! This module owns menu construction and the actions that operate on the
//! active or explicitly targeted editor. Quit walks windows in
//! window-priority order and prompts each unsaved document's close guard one
//! at a time: a refused close pauses the quit flow on that window's dialog,
//! and the flow resumes from the next window once the user makes a choice.

use std::path::{Path, PathBuf};

use anyhow::Context as _;
use gpui::*;

use crate::components::{
    AddLanguageConfig, AddThemeConfig, CheckForUpdates, CloseWindow, ExportHtml, ExportPdf, Find,
    FindNext, FindPrevious, InstallCliTool, NewWindow, NoRecentFiles, OpenFile, OpenFolder,
    OpenPreferences, OpenRecentFile, QuitApplication, Replace, ReplaceAll, SaveDocument,
    SaveDocumentAs, SelectLanguage, SelectNextWindow, SelectPreviousWindow, SelectTheme, ShowAbout,
    ToggleWorkspace, UninstallCliTool,
};
use crate::config::{
    apply_configured_language, apply_configured_theme, import_language_config_and_select,
    import_theme_config_and_select, open_preferences_window, read_recent_files, record_recent_file,
    remove_recent_file,
};
use crate::editor::{Editor, InfoDialogKind};
use crate::export::ExportFormat;
use crate::i18n::I18nManager;
use crate::theme::ThemeManager;
use crate::window_chrome::velotype_window_options;
use crate::{LaunchTarget, resolve_launch_target};

/// Global app-menu state for platform menu lifecycle hooks.
#[derive(Default)]
pub(crate) struct AppMenuState {
    /// Retains the callback that quits when the final app window closes.
    window_closed_subscription: Option<Subscription>,
}

impl Global for AppMenuState {}

/// Global state for a quit flow paused at an unsaved-changes prompt.
#[derive(Default)]
pub(crate) struct PendingQuit {
    /// Editor entity and window of the dialog currently awaiting a choice.
    prompt: Option<(EntityId, AnyWindowHandle)>,
}

impl Global for PendingQuit {}

/// Builds the initial window title from a filename, or uses the app name alone.
fn window_title(file_path: Option<&Path>) -> SharedString {
    if let Some(path) = file_path {
        // OsStr::to_string_lossy returns Cow<str>; calling .to_string() on
        // it always allocates a fresh String, even for the valid-UTF-8 path
        // (the common case). Borrow the Cow directly into format! — its
        // Display impl writes the borrowed bytes straight into the output
        // String, no intermediate allocation.
        format!(
            "Velotype - {}",
            path.file_name()
                .map(|name| name.to_string_lossy())
                .unwrap_or_else(|| path.to_string_lossy())
        )
        .into()
    } else {
        SharedString::new("Velotype")
    }
}

/// Opens an editor window for the given Markdown content and optional path.
///
/// Installs the native input filter before activation and attaches the close
/// guard. Panics if window creation or the initial window update fails.
pub(crate) fn open_editor_window(
    cx: &mut App,
    markdown: String,
    file_path: Option<PathBuf>,
) -> WindowHandle<Editor> {
    let bounds = Bounds::centered(None, size(px(1080.), px(720.)), cx);
    let title = window_title(file_path.as_deref());
    let handle = cx
        .open_window(
            velotype_window_options(title, bounds),
            move |_window, cx| cx.new(move |cx| Editor::from_markdown(cx, markdown, file_path)),
        )
        .unwrap();

    handle
        .update(cx, |editor, window, cx| {
            crate::ime::install_window_input_filter(window);
            window.activate_window();
            editor.force_install_close_guard(cx, window);
        })
        .expect("newly opened editor window should be updateable");

    handle
}

/// Brings an already-open editor window for `path` to the foreground, returning
/// `true` when one was found so the caller skips opening a duplicate.
///
/// Paths are compared canonically so a symlinked or differently-normalized
/// path still matches the window already showing that document.
fn activate_existing_window_for_file(cx: &mut App, path: &Path) -> bool {
    let target = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    for window in cx.windows() {
        let Some(handle) = window.downcast::<Editor>() else {
            continue;
        };
        let already_open = handle
            .update(cx, |editor, _window, _cx| {
                editor
                    .open_file_path()
                    .map(|open| {
                        std::fs::canonicalize(open).unwrap_or_else(|_| open.to_path_buf()) == target
                    })
                    .unwrap_or(false)
            })
            .unwrap_or(false);
        if already_open {
            let _ = handle.update(cx, |_editor, window, _cx| {
                window.activate_window();
            });
            return true;
        }
    }
    false
}

/// Handles a Finder/single-instance open request, which may name a file or a
/// directory — the same resolution the CLI applies, so both paths behave
/// identically.
pub(crate) fn open_file_in_new_window(cx: &mut App, path: &Path) -> anyhow::Result<()> {
    match resolve_launch_target(path) {
        LaunchTarget::File {
            path: file_path,
            from_directory,
        } => {
            // If this document is already open, focus its window instead of opening a
            // duplicate (single-instance / Finder / open-recent behavior).
            if activate_existing_window_for_file(cx, &file_path) {
                return Ok(());
            }
            let markdown = std::fs::read_to_string(&file_path)
                .with_context(|| format!("failed to read '{}'", file_path.display()))?;
            let handle = open_editor_window(cx, markdown, Some(file_path.clone()));
            record_recent_file_and_refresh(&file_path, cx);
            if from_directory {
                handle
                    .update(cx, |editor, _window, cx| {
                        editor.reveal_workspace_drawer(cx);
                    })
                    .expect("newly opened editor window should be updateable");
            }
        }
        LaunchTarget::EmptyInDirectory(dir) => {
            let handle = open_editor_window(cx, String::new(), None);
            handle
                .update(cx, |editor, _window, cx| {
                    editor.set_workspace_root_override(dir, cx);
                    editor.reveal_workspace_drawer(cx);
                })
                .expect("newly opened editor window should be updateable");
        }
    }
    Ok(())
}

/// Records a recent path and refreshes menus/windows, logging persistence errors.
fn record_recent_file_and_refresh(path: &Path, cx: &mut App) {
    if let Err(err) = record_recent_file(path) {
        eprintln!("failed to update recent file history: {err}");
        return;
    }
    install_menus(cx);
    cx.refresh_windows();
}

#[cfg(target_os = "macos")]
/// Check whether `/usr/local/bin/velotype` is correctly installed for this app.
///
/// Compares the canonicalized link target (or raw target if that fails) with
/// the running executable path; relative targets resolve from the link's parent.
fn is_cli_symlink_current_app() -> bool {
    let link = std::path::Path::new("/usr/local/bin/velotype");
    let Ok(target) = std::fs::read_link(link) else {
        return false; // does not exist or not a symlink
    };
    let resolved = if target.is_absolute() {
        // Canonicalize the target itself (may fail if dangling).
        std::fs::canonicalize(&target).unwrap_or(target)
    } else {
        // Relative — resolve from symlink's parent directory.
        link.parent()
            .unwrap_or(std::path::Path::new("/"))
            .join(&target)
            .canonicalize()
            .unwrap_or(target)
    };
    match std::env::current_exe() {
        Ok(exe) => resolved == exe,
        Err(_) => false,
    }
}

#[cfg(any(target_os = "macos", test))]
/// Quotes an AppleScript string, escaping backslashes, quotes, and line endings.
fn applescript_string_literal(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len() + 2);
    escaped.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            _ => escaped.push(ch),
        }
    }
    escaped.push('"');
    escaped
}

#[cfg(target_os = "macos")]
/// Prompts for administrator privileges to link a bundled app's CLI executable.
pub(crate) fn install_cli_tool(cx: &mut App) {
    use std::process::Command;

    let bin_link = "/usr/local/bin/velotype";
    let strings = cx.global::<I18nManager>().strings();

    let current_exe = match std::env::current_exe() {
        Ok(path) => path,
        Err(err) => {
            show_install_cli_error(cx, &format!("Failed to get executable path: {err}"));
            return;
        }
    };

    // Only allow from a portable .app bundle (e.g. drag-installed to /Applications)
    if !current_exe
        .to_string_lossy()
        .contains(".app/Contents/MacOS/")
    {
        show_install_cli_error(
            cx,
            "Command-line tool installation requires running from an .app bundle.\n\n\
             If the app was installed via the `.pkg` installer,\n\
             the CLI command is configured automatically.",
        );
        return;
    }

    let exe_path = applescript_string_literal(&current_exe.to_string_lossy());
    let link_path = applescript_string_literal(bin_link);
    let script = format!(
        r#"set exePath to {exe_path}
set linkPath to {link_path}
do shell script "rm -f " & quoted form of linkPath & linefeed & "ln -s " & quoted form of exePath & space & quoted form of linkPath with administrator privileges"#
    );

    match Command::new("osascript").arg("-e").arg(&script).output() {
        Ok(output) => {
            if output.status.success() {
                let title = "CLI Command Installed";
                let detail = format!(
                    "Successfully installed! You can now use 'velotype' from the terminal:\n\n\
                     \x1b[1mvelotype README.md\x1b[0m\n\
                     \x1b[1mvelotype file1.md file2.md\x1b[0m\n\n\
                     Location: {bin_link}\n\n\
                     Note: If you move or delete Velotype.app,\n\
                     the 'velotype' command will stop working\n\
                     automatically (no cleanup needed)."
                );
                if let Some(window) = cx.active_window() {
                    let ok = strings.info_dialog_ok.clone();
                    let _ = window.update(cx, |_view, window, cx| {
                        let _ = window.prompt(
                            PromptLevel::Info,
                            &title,
                            Some(&detail),
                            &[ok.as_str()],
                            cx,
                        );
                    });
                }
            } else {
                // User pressed Cancel on the admin password dialog
                // or the link creation failed for another reason.
                let stderr = String::from_utf8_lossy(&output.stderr).to_string();
                let detail = if stderr.contains("User canceled") || stderr.contains("(-128)") {
                    "Installation cancelled.".to_string()
                } else {
                    format!("Installation failed: {stderr}")
                };
                show_install_cli_error(cx, &detail);
            }
        }
        Err(err) => {
            show_install_cli_error(cx, &format!("Failed to run installer: {err}"));
        }
    }
    // Refresh menus so the label changes between Install -> Uninstall.
    install_menus(cx);
}

#[cfg(target_os = "macos")]
/// Removes the CLI symlink with administrator approval if it targets this app.
pub(crate) fn uninstall_cli_tool(cx: &mut App) {
    use std::process::Command;

    let bin_link = "/usr/local/bin/velotype";
    let strings = cx.global::<I18nManager>().strings();

    if !is_cli_symlink_current_app() {
        show_install_cli_error(cx, "CLI command is not installed for this app.");
        return;
    }

    let link_path = applescript_string_literal(bin_link);
    let script = format!(
        r#"set linkPath to {link_path}
do shell script "rm -f " & quoted form of linkPath with administrator privileges"#
    );

    match Command::new("osascript").arg("-e").arg(&script).output() {
        Ok(output) => {
            if output.status.success() {
                let title = "CLI Command Uninstalled";
                let detail = "CLI command has been removed successfully.".to_string();
                if let Some(window) = cx.active_window() {
                    let ok = strings.info_dialog_ok.clone();
                    let _ = window.update(cx, |_view, window, cx| {
                        let _ = window.prompt(
                            PromptLevel::Info,
                            &title,
                            Some(&detail),
                            &[ok.as_str()],
                            cx,
                        );
                    });
                }
            } else {
                let stderr = String::from_utf8_lossy(&output.stderr).to_string();
                let detail = if stderr.contains("User canceled") || stderr.contains("(-128)") {
                    "Uninstall cancelled.".to_string()
                } else {
                    format!("Uninstall failed: {stderr}")
                };
                show_install_cli_error(cx, &detail);
            }
        }
        Err(err) => {
            show_install_cli_error(cx, &format!("Failed to run uninstaller: {err}"));
        }
    }
    // Refresh menus so the label changes between Install -> Uninstall.
    install_menus(cx);
}

#[cfg(not(target_os = "macos"))]
/// Reports that CLI symlink installation is only supported on macOS.
pub(crate) fn install_cli_tool(cx: &mut App) {
    show_install_cli_error(
        cx,
        "Command-line tool installation is only available on macOS.",
    );
}

#[cfg(not(target_os = "macos"))]
/// Reports that CLI symlink removal is only supported on macOS.
pub(crate) fn uninstall_cli_tool(cx: &mut App) {
    show_install_cli_error(
        cx,
        "Command-line tool uninstallation is only available on macOS.",
    );
}

/// Shows a critical CLI-operation prompt, or logs it when no window is active.
fn show_install_cli_error(cx: &mut App, detail: &str) {
    let strings = cx.global::<I18nManager>().strings();
    let title = "Install Command-Line Tool Failed";

    if let Some(window) = cx.active_window() {
        let ok = strings.info_dialog_ok.clone();
        let _ = window.update(cx, |_view, window, cx| {
            let _ = window.prompt(
                PromptLevel::Critical,
                title,
                Some(detail),
                &[ok.as_str()],
                cx,
            );
        });
    } else {
        eprintln!("{title}: {detail}");
    }
}

/// Updates recent-file history and menus after an editor saves a document.
pub(crate) fn record_recent_file_from_editor(path: &Path, cx: &mut App) {
    record_recent_file_and_refresh(path, cx);
}

/// Shows a critical prompt on the supplied window, or logs if none was supplied.
fn show_window_prompt(window: Option<AnyWindowHandle>, title: &str, detail: &str, cx: &mut App) {
    if let Some(window) = window {
        let ok = cx.global::<I18nManager>().strings().info_dialog_ok.clone();
        let _ = window.update(cx, |_view, window, cx| {
            let buttons = [ok.as_str()];
            let _ = window.prompt(PromptLevel::Critical, title, Some(detail), &buttons, cx);
        });
    } else {
        eprintln!("{title}: {detail}");
    }
}

/// Updates only an active editor window, returning `None` if it is unavailable.
fn with_active_editor<R>(
    cx: &mut App,
    update: impl FnOnce(&mut Editor, &mut Window, &mut Context<Editor>) -> R,
) -> Option<R> {
    let window = cx.active_window()?.downcast::<Editor>()?;
    window.update(cx, update).ok()
}

/// Requests an information overlay on the active editor, if there is one.
fn show_info_dialog_on_active_editor(cx: &mut App, kind: InfoDialogKind) {
    let _ = with_active_editor(cx, move |editor, _window, cx| {
        editor.show_info_dialog(kind, cx);
    });
}

/// Delegates an update check to the active editor, if there is one.
fn request_update_check_on_active_editor(cx: &mut App) {
    let _ = with_active_editor(cx, |editor, window, cx| {
        editor.request_check_updates(window, cx);
    });
}

/// Loads recent paths for menus, using an empty list if history cannot be read.
fn recent_files_for_menu() -> Vec<PathBuf> {
    match read_recent_files() {
        Ok(paths) => paths,
        Err(err) => {
            eprintln!("failed to read recent file history: {err}");
            Vec::new()
        }
    }
}

/// Opens a recent document, directing errors to the currently active window.
fn open_recent_file(cx: &mut App, path: PathBuf) {
    let error_window = cx.active_window();
    open_recent_file_with_error_window(cx, path, error_window);
}

/// Opens a recent path, pruning missing entries and reporting errors on the target.
fn open_recent_file_with_error_window(
    cx: &mut App,
    path: PathBuf,
    error_window: Option<AnyWindowHandle>,
) {
    if !path.is_file() {
        if let Err(err) = remove_recent_file(&path) {
            eprintln!("failed to remove missing recent file: {err}");
        }
        install_menus(cx);
        cx.refresh_windows();
        let strings = cx.global::<I18nManager>().strings().clone();
        let detail = strings
            .recent_file_missing_message_template
            .replace("{path}", &path.to_string_lossy());
        show_window_prompt(
            error_window,
            &strings.recent_file_missing_title,
            &detail,
            cx,
        );
        return;
    }

    if let Err(err) = open_file_in_new_window(cx, &path) {
        let title = cx
            .global::<I18nManager>()
            .strings()
            .open_failed_title
            .clone();
        show_window_prompt(error_window, &title, &err.to_string(), cx);
    }
}

/// Identifies menu commands routed with an editor target, including guarded quit.
fn is_editor_scoped_menu_action(action: &dyn Action) -> bool {
    action.as_any().is::<SaveDocument>()
        || action.as_any().is::<SaveDocumentAs>()
        || action.as_any().is::<ExportHtml>()
        || action.as_any().is::<ExportPdf>()
        || action.as_any().is::<QuitApplication>()
        || action.as_any().is::<CloseWindow>()
        || action.as_any().is::<CheckForUpdates>()
        || action.as_any().is::<ShowAbout>()
        || action.as_any().is::<InstallCliTool>()
        || action.as_any().is::<UninstallCliTool>()
        || action.as_any().is::<ToggleWorkspace>()
}

/// Identifies commands that can dispatch immediately from an editor's menu.
fn is_window_context_menu_action(action: &dyn Action) -> bool {
    action.as_any().is::<NewWindow>()
        || action.as_any().is::<OpenFile>()
        || action.as_any().is::<OpenFolder>()
        || action.as_any().is::<OpenPreferences>()
        || action.as_any().is::<OpenRecentFile>()
        || action.as_any().is::<NoRecentFiles>()
        || action.as_any().is::<AddLanguageConfig>()
        || action.as_any().is::<AddThemeConfig>()
        || action.as_any().is::<InstallCliTool>()
        || action.as_any().is::<UninstallCliTool>()
        || is_editor_scoped_menu_action(action)
}

/// Lists distinct windows: active first, then stack order, then any remaining ones.
fn current_window_candidates(cx: &mut App) -> Vec<AnyWindowHandle> {
    let mut candidates = Vec::new();
    let mut push_unique = |window: AnyWindowHandle| {
        if candidates
            .iter()
            .all(|candidate: &AnyWindowHandle| candidate.window_id() != window.window_id())
        {
            candidates.push(window);
        }
    };

    if let Some(window) = cx.active_window() {
        push_unique(window);
    }
    if let Some(windows) = cx.window_stack() {
        for window in windows {
            push_unique(window);
        }
    }
    for window in cx.windows() {
        push_unique(window);
    }

    candidates
}

/// Cycles focus to the next (or previous) editor window, matching the macOS
/// cmd-` / cmd-shift-` "move focus to next/previous window" convention.
///
/// Wired as an app action rather than relying on AppKit's built-in cycling:
/// gpui consumes the key event for its own dispatch, so it never reaches the
/// system window-cycling handler. Only editor windows participate (dialogs and
/// the preferences window are skipped); ordering follows `cx.windows()`.
pub(crate) fn cycle_editor_window(cx: &mut App, forward: bool) {
    let editor_windows: Vec<AnyWindowHandle> = cx
        .windows()
        .into_iter()
        .filter(|window| window.downcast::<Editor>().is_some())
        .collect();
    if editor_windows.len() < 2 {
        return;
    }

    let active_id = cx.active_window().map(|window| window.window_id());
    let current = active_id
        .and_then(|id| {
            editor_windows
                .iter()
                .position(|window| window.window_id() == id)
        })
        .unwrap_or(0);

    let count = editor_windows.len();
    let next = if forward {
        (current + 1) % count
    } else {
        (current + count - 1) % count
    };

    if let Some(target) = editor_windows[next].downcast::<Editor>() {
        let _ = target.update(cx, |_editor, window, _cx| {
            window.activate_window();
        });
    }
}

/// Returns whether an editor accepted the close request, not whether it closed.
fn request_close_editor_window(window: AnyWindowHandle, cx: &mut App) -> bool {
    let Some(window) = window.downcast::<Editor>() else {
        return false;
    };

    window
        .update(cx, |editor, window, cx| {
            editor.request_close_current_window(window, cx);
        })
        .is_ok()
}

/// Requests closing the first available editor; quits if no windows exist.
fn request_close_current_editor_window(cx: &mut App) {
    let candidates = current_window_candidates(cx);
    if candidates.is_empty() {
        cx.quit();
        return;
    }

    for window in candidates {
        if request_close_editor_window(window, cx) {
            return;
        }
    }
}

/// Requests application quit. Deferred so it never runs inside a window's
/// update borrow: this handler is dispatched to the focused editor window
/// (cmd-Q and the in-window menu both route through it), and `quit_now` calls
/// `Window::update` on each window to check for unsaved changes. Updating the
/// already-borrowed window would fail with "window not found" — re-entrancy,
/// not a missing window — which previously aborted every quit attempt.
///
/// When a window refuses to close, the quit flow pauses on that window's
/// unsaved-changes dialog; a subsequent quit request re-raises the pending
/// prompt instead of re-prompting every dirty window again.
pub(crate) fn request_quit_application(cx: &mut App) {
    cx.defer(quit_now);
}

/// Returns the window whose unsaved-changes dialog pauses the quit flow.
pub(crate) fn pending_quit_prompt_window(cx: &App) -> Option<AnyWindowHandle> {
    cx.try_global::<PendingQuit>()
        .and_then(|pending| pending.prompt)
        .map(|(_, window)| window)
}

/// Clears a quit flow paused on this editor's unsaved-changes dialog. Called
/// when the user cancels the dialog or aborts a close-after-save, so a later
/// quit attempt restarts the walk from the first window.
pub(crate) fn cancel_pending_quit(editor: EntityId, cx: &mut App) {
    let is_pending = cx
        .try_global::<PendingQuit>()
        .and_then(|pending| pending.prompt)
        .is_some_and(|(pending_editor, _)| pending_editor == editor);
    if is_pending {
        cx.global_mut::<PendingQuit>().prompt = None;
    }
}

/// Walks windows in priority order, prompting each unsaved document's close
/// guard until one refuses; a refusal pauses the flow on that dialog.
fn quit_now(cx: &mut App) {
    // Re-raise the dialog that paused the previous quit attempt.
    if let Some(window) = pending_quit_prompt_window(cx) {
        if cx.windows().iter().any(|open| open.window_id() == window.window_id()) {
            // `activate_window` only orders the window front within this
            // process; `App::activate` raises the app itself so the prompt is
            // visible over other applications. Call it outside the window
            // update to avoid re-entering a borrowed window.
            cx.activate(true);
            if let Some(editor) = window.downcast::<Editor>() {
                let _ = editor.update(cx, |editor, win, cx| {
                    win.activate_window();
                    editor.focus_unsaved_changes_dialog(win, cx);
                });
            }
            return;
        }
        // The window closed while the prompt was pending; drop the stale state.
        if cx.try_global::<PendingQuit>().is_some() {
            cx.global_mut::<PendingQuit>().prompt = None;
        }
    }

    for window in current_window_candidates(cx) {
        let Some(editor) = window.downcast::<Editor>() else {
            continue;
        };
        let mut paused_entity: Option<EntityId> = None;
        let should_close = editor
            .update(cx, |editor, win, cx| {
                let should_close = editor.on_window_should_close(win, cx);
                if !should_close {
                    win.activate_window();
                    paused_entity = Some(cx.entity_id());
                }
                should_close
            })
            .unwrap_or(true);
        if !should_close {
            if let Some(entity) = paused_entity {
                begin_pending_quit(entity, window, cx);
            }
            // Same app-level raise as the re-raise path above: the new prompt
            // must surface over other applications, not just within this one.
            cx.activate(true);
            return;
        }
    }

    cx.quit();
}

/// Records the window that refused to close so a later quit request pauses on
/// its dialog; the window-close hook installed by `init` resumes the flow once
/// this window is dismissed.
fn begin_pending_quit(editor: EntityId, window: AnyWindowHandle, cx: &mut App) {
    if cx.try_global::<PendingQuit>().is_none() {
        cx.set_global(PendingQuit::default());
    }
    cx.global_mut::<PendingQuit>().prompt = Some((editor, window));
}

/// Update guards save without closing windows, so the prepared update remains reachable.
pub(crate) fn editors_allow_update_except(except: Option<AnyWindowHandle>, cx: &mut App) -> bool {
    editors_allow_operation_except(except, Editor::allow_update_restart, cx)
}

fn editors_allow_operation_except(
    except: Option<AnyWindowHandle>,
    guard: fn(&mut Editor, &mut Window, &mut Context<Editor>) -> bool,
    cx: &mut App,
) -> bool {
    let candidates = current_window_candidates(cx);
    for window in candidates {
        if except.is_some_and(|except| except.window_id() == window.window_id()) {
            continue;
        }
        let Some(window) = window.downcast::<Editor>() else {
            continue;
        };

        let should_close = window
            .update(cx, |editor, window, cx| guard(editor, window, cx))
            .unwrap_or(false);
        if !should_close {
            return false;
        }
    }
    true
}

/// Executes one of the app-menu actions against the current application state.
pub(crate) fn dispatch_menu_action(action: &dyn Action, cx: &mut App) {
    if action.as_any().is::<NewWindow>() {
        open_editor_window(cx, String::new(), None);
    } else if action.as_any().is::<OpenFile>() {
        prompt_and_open_files(cx);
    } else if action.as_any().is::<OpenFolder>() {
        prompt_and_open_folder(cx);
    } else if action.as_any().is::<OpenPreferences>() {
        open_preferences_window(cx);
    } else if let Some(action) = action.as_any().downcast_ref::<OpenRecentFile>() {
        open_recent_file(cx, PathBuf::from(&action.path));
    } else if action.as_any().is::<NoRecentFiles>() {
    } else if action.as_any().is::<AddLanguageConfig>() {
        prompt_and_import_language_config(cx);
    } else if action.as_any().is::<AddThemeConfig>() {
        prompt_and_import_theme_config(cx);
    } else if action.as_any().is::<SaveDocument>() {
        let _ = with_active_editor(cx, |editor, window, cx| editor.save_document(window, cx));
    } else if action.as_any().is::<SaveDocumentAs>() {
        let _ = with_active_editor(cx, |editor, window, cx| editor.save_document_as(window, cx));
    } else if action.as_any().is::<Find>() {
        let _ = with_active_editor(cx, |editor, window, cx| editor.on_find(&Find, window, cx));
    } else if action.as_any().is::<FindNext>() {
        let _ = with_active_editor(cx, |editor, window, cx| {
            editor.on_find_next(&FindNext, window, cx)
        });
    } else if action.as_any().is::<FindPrevious>() {
        let _ = with_active_editor(cx, |editor, window, cx| {
            editor.on_find_previous(&FindPrevious, window, cx)
        });
    } else if action.as_any().is::<Replace>() {
        let _ = with_active_editor(cx, |editor, window, cx| {
            editor.on_replace(&Replace, window, cx)
        });
    } else if action.as_any().is::<ReplaceAll>() {
        let _ = with_active_editor(cx, |editor, window, cx| {
            editor.on_replace_all_action(&ReplaceAll, window, cx)
        });
    } else if action.as_any().is::<ExportHtml>() {
        let _ = with_active_editor(cx, |editor, window, cx| {
            editor.export_document_via_prompt(ExportFormat::Html, window, cx)
        });
    } else if action.as_any().is::<ExportPdf>() {
        let _ = with_active_editor(cx, |editor, window, cx| {
            editor.export_document_via_prompt(ExportFormat::Pdf, window, cx)
        });
    } else if let Some(action) = action.as_any().downcast_ref::<SelectTheme>() {
        match apply_configured_theme(cx, &action.theme_id) {
            Ok(changed) => {
                if changed {
                    install_menus(cx);
                    cx.refresh_windows();
                }
            }
            Err(err) => {
                let title = cx
                    .global::<I18nManager>()
                    .strings()
                    .preferences_save_failed_title
                    .clone();
                show_window_prompt(cx.active_window(), &title, &err.to_string(), cx);
            }
        }
    } else if let Some(action) = action.as_any().downcast_ref::<SelectLanguage>() {
        match apply_configured_language(cx, &action.language_id) {
            Ok(changed) => {
                if changed {
                    install_menus(cx);
                    cx.refresh_windows();
                }
            }
            Err(err) => {
                let title = cx
                    .global::<I18nManager>()
                    .strings()
                    .preferences_save_failed_title
                    .clone();
                show_window_prompt(cx.active_window(), &title, &err.to_string(), cx);
            }
        }
    } else if action.as_any().is::<CheckForUpdates>() {
        request_update_check_on_active_editor(cx);
    } else if action.as_any().is::<ShowAbout>() {
        show_info_dialog_on_active_editor(cx, InfoDialogKind::About);
    } else if action.as_any().is::<InstallCliTool>() {
        install_cli_tool(cx);
    } else if action.as_any().is::<UninstallCliTool>() {
        uninstall_cli_tool(cx);
    } else if action.as_any().is::<ToggleWorkspace>() {
        let _ = with_active_editor(cx, |editor, window, cx| {
            editor.toggle_workspace_drawer(window, cx);
        });
    } else if action.as_any().is::<QuitApplication>() {
        request_quit_application(cx);
    } else if action.as_any().is::<CloseWindow>() {
        request_close_current_editor_window(cx);
    } else if action.as_any().is::<SelectNextWindow>() {
        cycle_editor_window(cx, true);
    } else if action.as_any().is::<SelectPreviousWindow>() {
        cycle_editor_window(cx, false);
    }
}

/// Dispatches window-context commands immediately using the supplied editor.
///
/// Activates that window and uses it for prompt errors. Other commands are
/// deferred to app-wide dispatch; quit still checks all editor close guards.
pub(crate) fn dispatch_menu_action_for_editor(
    action: &dyn Action,
    target: &WeakEntity<Editor>,
    window: &mut Window,
    cx: &mut App,
) {
    if !is_window_context_menu_action(action) {
        let deferred_action = action.boxed_clone();
        cx.defer(move |cx| {
            dispatch_menu_action(deferred_action.as_ref(), cx);
        });
        return;
    }

    window.activate_window();
    let current_window = Some(window.window_handle());

    if action.as_any().is::<NewWindow>() {
        open_editor_window(cx, String::new(), None);
    } else if action.as_any().is::<OpenFile>() {
        prompt_and_open_files_with_error_window(cx, current_window);
    } else if action.as_any().is::<OpenFolder>() {
        prompt_and_open_folder_with_error_window(cx, current_window);
    } else if action.as_any().is::<OpenPreferences>() {
        open_preferences_window(cx);
    } else if let Some(action) = action.as_any().downcast_ref::<OpenRecentFile>() {
        open_recent_file_with_error_window(cx, PathBuf::from(&action.path), current_window);
    } else if action.as_any().is::<NoRecentFiles>() {
    } else if action.as_any().is::<AddLanguageConfig>() {
        prompt_and_import_language_config_with_error_window(cx, current_window);
    } else if action.as_any().is::<AddThemeConfig>() {
        prompt_and_import_theme_config_with_error_window(cx, current_window);
    } else if action.as_any().is::<SaveDocument>() {
        let _ = target.update(cx, |editor, cx| editor.request_save_document(cx));
    } else if action.as_any().is::<SaveDocumentAs>() {
        let _ = target.update(cx, |editor, cx| editor.request_save_document_as(cx));
    } else if action.as_any().is::<ExportHtml>() {
        let _ = target.update(cx, |editor, cx| {
            editor.export_document_via_prompt(ExportFormat::Html, window, cx);
        });
    } else if action.as_any().is::<ExportPdf>() {
        let _ = target.update(cx, |editor, cx| {
            editor.export_document_via_prompt(ExportFormat::Pdf, window, cx);
        });
    } else if action.as_any().is::<QuitApplication>() {
        request_quit_application(cx);
    } else if action.as_any().is::<CloseWindow>() {
        let _ = target.update(cx, |editor, cx| {
            editor.request_close_current_window(window, cx);
        });
    } else if action.as_any().is::<CheckForUpdates>() {
        let _ = target.update(cx, |editor, cx| {
            editor.request_check_updates(window, cx);
        });
    } else if action.as_any().is::<ShowAbout>() {
        let _ = target.update(cx, |editor, cx| {
            editor.show_info_dialog(InfoDialogKind::About, cx)
        });
    } else if action.as_any().is::<InstallCliTool>() {
        install_cli_tool(cx);
    } else if action.as_any().is::<UninstallCliTool>() {
        uninstall_cli_tool(cx);
    } else if action.as_any().is::<ToggleWorkspace>() {
        let _ = target.update(cx, |editor, cx| {
            editor.toggle_workspace_drawer(window, cx);
        });
    }
}

/// Builds localized platform menus with current theme/language and recent paths.
fn build_menus(
    theme_manager: &ThemeManager,
    i18n_manager: &I18nManager,
    recent_files: &[PathBuf],
) -> Vec<Menu> {
    let current_theme_id = theme_manager.current_theme_id().to_string();
    let current_language_id = i18n_manager.current_language_id().to_string();
    let strings = i18n_manager.strings().clone();
    let mut theme_items = theme_manager
        .available_themes()
        .iter()
        .map(|entry| {
            let label = if entry.id.as_str() == current_theme_id {
                format!("\u{2713} {}", entry.name)
            } else {
                entry.name.to_string()
            };
            MenuItem::action(
                label,
                SelectTheme {
                    theme_id: entry.id.to_string(),
                },
            )
        })
        .collect::<Vec<_>>();
    theme_items.push(MenuItem::separator());
    theme_items.push(MenuItem::action(
        strings.menu_add_theme_config.clone(),
        AddThemeConfig,
    ));

    let mut language_items = i18n_manager
        .available_languages()
        .iter()
        .map(|entry| {
            let name = entry.name.to_string();
            let label = if entry.id.as_str() == current_language_id {
                format!("\u{2713} {name}")
            } else {
                name
            };
            MenuItem::action(
                label,
                SelectLanguage {
                    language_id: entry.id.to_string(),
                },
            )
        })
        .collect::<Vec<_>>();
    language_items.push(MenuItem::separator());
    language_items.push(MenuItem::action(
        strings.menu_add_language_config.clone(),
        AddLanguageConfig,
    ));

    let recent_items = if recent_files.is_empty() {
        vec![MenuItem::action(
            strings.menu_no_recent_files.clone(),
            NoRecentFiles,
        )]
    } else {
        recent_files
            .iter()
            .map(|path| {
                // into_owned on a Cow<str> reuses the Cow::Owned variant
                // (no copy) when the OS string is valid UTF-8 — the common
                // case — and only allocates for the lossy fallback. The
                // previous .to_string_lossy().to_string() always allocated.
                let label = path.to_string_lossy().into_owned();
                MenuItem::action(label.clone(), OpenRecentFile { path: label })
            })
            .collect()
    };

    // Find/replace entries sit directly in the Edit menu so the search bar and
    // its navigation are reachable without recalling a shortcut.
    let edit_items = vec![
        MenuItem::action(strings.menu_find.clone(), Find),
        MenuItem::action(strings.menu_find_next.clone(), FindNext),
        MenuItem::action(strings.menu_find_previous.clone(), FindPrevious),
        MenuItem::separator(),
        MenuItem::action(strings.menu_replace.clone(), Replace),
        MenuItem::action(strings.menu_replace_all.clone(), ReplaceAll),
    ];

    #[cfg(target_os = "macos")]
    let initial_menus = {
        // On macOS, the first menu is the app menu (macOS overrides its title
        // with the app name). File operations go in a separate "File" menu to
        // match standard macOS conventions.
        vec![
            Menu {
                name: "Velotype".into(),
                disabled: false,
                items: vec![
                    MenuItem::action(strings.menu_preferences.clone(), OpenPreferences),
                    MenuItem::separator(),
                    MenuItem::action(strings.menu_quit.clone(), QuitApplication),
                ],
            },
            Menu {
                name: strings.menu_file.into(),
                disabled: false,
                items: vec![
                    MenuItem::action(strings.menu_new_window.clone(), NewWindow),
                    MenuItem::action(strings.menu_close_window.clone(), CloseWindow),
                    MenuItem::action(strings.menu_open_file.clone(), OpenFile),
                    MenuItem::action(strings.menu_open_folder.clone(), OpenFolder),
                    MenuItem::submenu(Menu {
                        name: strings.menu_open_recent_file.clone().into(),
                        disabled: false,
                        items: recent_items,
                    }),
                    MenuItem::separator(),
                    MenuItem::action(strings.menu_save.clone(), SaveDocument),
                    MenuItem::action(strings.menu_save_as.clone(), SaveDocumentAs),
                ],
            },
        ]
    };

    #[cfg(not(target_os = "macos"))]
    let initial_menus = {
        vec![Menu {
            name: strings.menu_file.into(),
            disabled: false,
            items: vec![
                MenuItem::action(strings.menu_new_window.clone(), NewWindow),
                MenuItem::action(strings.menu_close_window.clone(), CloseWindow),
                MenuItem::action(strings.menu_open_file.clone(), OpenFile),
                MenuItem::action(strings.menu_open_folder.clone(), OpenFolder),
                MenuItem::submenu(Menu {
                    name: strings.menu_open_recent_file.clone().into(),
                    disabled: false,
                    items: recent_items,
                }),
                MenuItem::action(strings.menu_preferences.clone(), OpenPreferences),
                MenuItem::separator(),
                MenuItem::action(strings.menu_save.clone(), SaveDocument),
                MenuItem::action(strings.menu_save_as.clone(), SaveDocumentAs),
                MenuItem::separator(),
                MenuItem::action(strings.menu_quit.clone(), QuitApplication),
            ],
        }]
    };

    #[cfg(target_os = "macos")]
    let help_items = {
        // Show different menu item depending on whether CLI is already
        // installed pointing to the current app.  Only portable
        // installations (drag-installed .app bundles) need this —
        // pkg-installed apps manage the symlink via postinstall.
        let cli_installed = is_cli_symlink_current_app();
        let mut items = vec![
            MenuItem::action(strings.menu_check_updates.clone(), CheckForUpdates),
            MenuItem::separator(),
        ];
        if cli_installed {
            items.push(MenuItem::action(
                SharedString::new(strings.menu_uninstall_cli_tool.as_str()),
                UninstallCliTool,
            ));
        } else {
            items.push(MenuItem::action(
                SharedString::new(strings.menu_install_cli_tool.as_str()),
                InstallCliTool,
            ));
        }
        items.push(MenuItem::separator());
        items.push(MenuItem::action(strings.menu_about.clone(), ShowAbout));
        items
    };
    #[cfg(not(target_os = "macos"))]
    let help_items = vec![
        MenuItem::action(strings.menu_check_updates.clone(), CheckForUpdates),
        MenuItem::separator(),
        MenuItem::action(strings.menu_about.clone(), ShowAbout),
    ];

    let mut menus = initial_menus;
    menus.push(Menu {
        disabled: false,
        name: strings.menu_edit.into(),
        items: edit_items,
    });
    menus.extend([
        Menu {
            name: strings.menu_export.into(),
            disabled: false,
            items: vec![
                MenuItem::action(strings.menu_export_html.clone(), ExportHtml),
                MenuItem::action(strings.menu_export_pdf.clone(), ExportPdf),
            ],
        },
        Menu {
            name: strings.menu_language.into(),
            disabled: false,
            items: language_items,
        },
        Menu {
            name: strings.menu_theme.into(),
            disabled: false,
            items: theme_items,
        },
        Menu {
            name: strings.menu_workspace.into(),
            disabled: false,
            items: vec![MenuItem::action(
                strings.menu_toggle_workspace.clone(),
                ToggleWorkspace,
            )],
        },
        Menu {
            name: strings.menu_help.into(),
            disabled: false,
            items: help_items,
        },
    ]);

    // Register a standard macOS "Window" menu. gpui hands any menu named
    // exactly "Window" to `NSApplication.setWindowsMenu_`, which makes AppKit
    // auto-populate the open-window list and enables the system window-cycling
    // shortcuts (cmd-` "Move focus to next window"). The name must be the
    // literal "Window" for that detection, so it is not localized. Placed just
    // before Help to match macOS menu-bar convention.
    #[cfg(target_os = "macos")]
    {
        let help_index = menus.len().saturating_sub(1);
        menus.insert(
            help_index,
            Menu {
                name: "Window".into(),
                disabled: false,
                items: vec![
                    MenuItem::action(strings.menu_next_window.clone(), SelectNextWindow),
                    MenuItem::action(strings.menu_previous_window.clone(), SelectPreviousWindow),
                    MenuItem::separator(),
                ],
            },
        );
    }

    menus
}

/// Replaces the app menu tree from the current registries and recent-file history.
pub(crate) fn install_menus(cx: &mut App) {
    let recent_files = recent_files_for_menu();
    let menus = build_menus(
        cx.global::<ThemeManager>(),
        cx.global::<I18nManager>(),
        &recent_files,
    );
    cx.set_menus(menus);
}

/// Prompts for documents and directs read failures to the current active window.
fn prompt_and_open_files(cx: &mut App) {
    let error_window = cx.active_window();
    prompt_and_open_files_with_error_window(cx, error_window);
}

/// Opens each selected file in a new window, reporting errors on a captured target.
fn prompt_and_open_files_with_error_window(cx: &mut App, error_window: Option<AnyWindowHandle>) {
    let prompt_title = cx
        .global::<I18nManager>()
        .strings()
        .open_markdown_files_prompt
        .clone();
    let prompt = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: true,
        prompt: Some(prompt_title.into()),
    });

    cx.spawn(async move |cx| match prompt.await {
        Ok(Ok(Some(paths))) => {
            let _ = cx.update(move |cx| {
                for path in paths {
                    if let Err(err) = open_file_in_new_window(cx, &path) {
                        let title = cx
                            .global::<I18nManager>()
                            .strings()
                            .open_failed_title
                            .clone();
                        show_window_prompt(error_window, &title, &err.to_string(), cx);
                    }
                }
            });
        }
        Ok(Err(err)) => {
            let detail = err.to_string();
            let _ = cx.update(move |cx| {
                let title = cx
                    .global::<I18nManager>()
                    .strings()
                    .open_failed_title
                    .clone();
                show_window_prompt(error_window, &title, &detail, cx);
            });
        }
        Ok(Ok(None)) | Err(_) => {}
    })
    .detach();
}

/// Starts language import with the active window as the error-prompt target.
fn prompt_and_open_folder(cx: &mut App) {
    let error_window = cx.active_window();
    prompt_and_open_folder_with_error_window(cx, error_window);
}

/// Folder counterpart to [`prompt_and_open_files_with_error_window`]. The
/// chosen directory goes through the same resolution as a `velotype <dir>`
/// launch, so the menu item and the CLI cannot drift apart.
fn prompt_and_open_folder_with_error_window(cx: &mut App, error_window: Option<AnyWindowHandle>) {
    let prompt_title = cx
        .global::<I18nManager>()
        .strings()
        .open_folder_prompt
        .clone();
    let prompt = cx.prompt_for_paths(PathPromptOptions {
        files: false,
        directories: true,
        multiple: false,
        prompt: Some(prompt_title.into()),
    });

    cx.spawn(async move |cx| match prompt.await {
        Ok(Ok(Some(paths))) => {
            let _ = cx.update(move |cx| {
                for path in paths {
                    if let Err(err) = open_file_in_new_window(cx, &path) {
                        let title = cx
                            .global::<I18nManager>()
                            .strings()
                            .open_failed_title
                            .clone();
                        show_window_prompt(error_window, &title, &err.to_string(), cx);
                    }
                }
            });
        }
        Ok(Err(err)) => {
            let detail = err.to_string();
            let _ = cx.update(move |cx| {
                let title = cx
                    .global::<I18nManager>()
                    .strings()
                    .open_failed_title
                    .clone();
                show_window_prompt(error_window, &title, &detail, cx);
            });
        }
        Ok(Ok(None)) | Err(_) => {}
    })
    .detach();
}

fn prompt_and_import_language_config(cx: &mut App) {
    let error_window = cx.active_window();
    prompt_and_import_language_config_with_error_window(cx, error_window);
}

/// Imports and selects a chosen language config, refreshing menus on success.
fn prompt_and_import_language_config_with_error_window(
    cx: &mut App,
    error_window: Option<AnyWindowHandle>,
) {
    let prompt_title = cx
        .global::<I18nManager>()
        .strings()
        .add_language_config_prompt
        .clone();
    let prompt = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: Some(prompt_title.into()),
    });

    cx.spawn(async move |cx| match prompt.await {
        Ok(Ok(Some(paths))) => {
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = cx.update(move |cx| {
                let result = import_language_config_and_select(cx, &path);
                match result {
                    Ok(_) => {
                        install_menus(cx);
                        cx.refresh_windows();
                    }
                    Err(err) => {
                        let title = cx
                            .global::<I18nManager>()
                            .strings()
                            .config_import_failed_title
                            .clone();
                        show_window_prompt(error_window, &title, &err.to_string(), cx);
                    }
                }
            });
        }
        Ok(Err(err)) => {
            let detail = err.to_string();
            let _ = cx.update(move |cx| {
                let title = cx
                    .global::<I18nManager>()
                    .strings()
                    .config_import_failed_title
                    .clone();
                show_window_prompt(error_window, &title, &detail, cx);
            });
        }
        Ok(Ok(None)) | Err(_) => {}
    })
    .detach();
}

/// Starts theme import with the active window as the error-prompt target.
fn prompt_and_import_theme_config(cx: &mut App) {
    let error_window = cx.active_window();
    prompt_and_import_theme_config_with_error_window(cx, error_window);
}

/// Imports and selects a chosen theme config, refreshing menus on success.
fn prompt_and_import_theme_config_with_error_window(
    cx: &mut App,
    error_window: Option<AnyWindowHandle>,
) {
    let prompt_title = cx
        .global::<I18nManager>()
        .strings()
        .add_theme_config_prompt
        .clone();
    let prompt = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: Some(prompt_title.into()),
    });

    cx.spawn(async move |cx| match prompt.await {
        Ok(Ok(Some(paths))) => {
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = cx.update(move |cx| {
                let result = import_theme_config_and_select(cx, &path);
                match result {
                    Ok(_) => {
                        install_menus(cx);
                        cx.refresh_windows();
                    }
                    Err(err) => {
                        let title = cx
                            .global::<I18nManager>()
                            .strings()
                            .config_import_failed_title
                            .clone();
                        show_window_prompt(error_window, &title, &err.to_string(), cx);
                    }
                }
            });
        }
        Ok(Err(err)) => {
            let detail = err.to_string();
            let _ = cx.update(move |cx| {
                let title = cx
                    .global::<I18nManager>()
                    .strings()
                    .config_import_failed_title
                    .clone();
                show_window_prompt(error_window, &title, &detail, cx);
            });
        }
        Ok(Ok(None)) | Err(_) => {}
    })
    .detach();
}

/// Quits after the final window closes, including on macOS.
fn handle_window_closed(cx: &mut App, window_id: WindowId) {
    // A quit flow paused on an unsaved-changes dialog resumes once that window
    // closes, because the user chose discard or save-and-close; deferring lets
    // the next unsaved document be prompted in turn.
    let paused_window_closed = cx
        .try_global::<PendingQuit>()
        .and_then(|pending| pending.prompt)
        .is_some_and(|(_, window)| window.window_id() == window_id);
    if paused_window_closed {
        cx.defer(quit_now);
        return;
    }
    if cx.windows().is_empty() {
        cx.quit();
    }
}

/// Installs menu state, action handlers, and the native menu bar.
///
/// When `activate` is true the app is brought to the foreground on launch
/// (`cx.activate(true)`). Pass false to open without stealing focus from the
/// frontmost app — e.g. a piped/scratch launch that should stay out of the way.
pub(crate) fn init(cx: &mut App, activate: bool) {
    cx.set_global(AppMenuState::default());
    cx.set_global(PendingQuit::default());
    let subscription = cx.on_window_closed(handle_window_closed);
    cx.global_mut::<AppMenuState>().window_closed_subscription = Some(subscription);

    cx.on_action(|_: &NewWindow, cx| {
        dispatch_menu_action(&NewWindow, cx);
    });
    cx.on_action(|_: &OpenFile, cx| {
        dispatch_menu_action(&OpenFile, cx);
    });
    cx.on_action(|_: &OpenFolder, cx| {
        dispatch_menu_action(&OpenFolder, cx);
    });
    cx.on_action(|_: &OpenPreferences, cx| {
        dispatch_menu_action(&OpenPreferences, cx);
    });
    cx.on_action(|action: &OpenRecentFile, cx| {
        dispatch_menu_action(action, cx);
    });
    cx.on_action(|_: &NoRecentFiles, cx| {
        dispatch_menu_action(&NoRecentFiles, cx);
    });
    cx.on_action(|_: &AddLanguageConfig, cx| {
        dispatch_menu_action(&AddLanguageConfig, cx);
    });
    cx.on_action(|_: &AddThemeConfig, cx| {
        dispatch_menu_action(&AddThemeConfig, cx);
    });
    cx.on_action(|_: &SaveDocument, cx| {
        dispatch_menu_action(&SaveDocument, cx);
    });
    cx.on_action(|_: &SaveDocumentAs, cx| {
        dispatch_menu_action(&SaveDocumentAs, cx);
    });
    cx.on_action(|_: &ExportHtml, cx| {
        dispatch_menu_action(&ExportHtml, cx);
    });
    cx.on_action(|_: &ExportPdf, cx| {
        dispatch_menu_action(&ExportPdf, cx);
    });
    cx.on_action(|action: &SelectTheme, cx| {
        dispatch_menu_action(action, cx);
    });
    cx.on_action(|action: &SelectLanguage, cx| {
        dispatch_menu_action(action, cx);
    });
    cx.on_action(|_: &CheckForUpdates, cx| {
        dispatch_menu_action(&CheckForUpdates, cx);
    });
    cx.on_action(|_: &ShowAbout, cx| {
        dispatch_menu_action(&ShowAbout, cx);
    });
    cx.on_action(|_: &ToggleWorkspace, cx| {
        dispatch_menu_action(&ToggleWorkspace, cx);
    });
    cx.on_action(|_: &QuitApplication, cx| {
        dispatch_menu_action(&QuitApplication, cx);
    });
    cx.on_action(|_: &CloseWindow, cx| {
        dispatch_menu_action(&CloseWindow, cx);
    });
    cx.on_action(|_: &SelectNextWindow, cx| {
        dispatch_menu_action(&SelectNextWindow, cx);
    });
    cx.on_action(|_: &SelectPreviousWindow, cx| {
        dispatch_menu_action(&SelectPreviousWindow, cx);
    });

    install_menus(cx);
    if activate {
        cx.activate(true);
    }
}

#[cfg(test)]
mod tests {
    use super::{applescript_string_literal, build_menus};
    use crate::components::{
        AddLanguageConfig, AddThemeConfig, CheckForUpdates, CloseWindow, ExportHtml, ExportPdf,
        NewWindow, NoRecentFiles, OpenFile, OpenPreferences, OpenRecentFile, QuitApplication,
        SaveDocument, SelectLanguage, SelectTheme, ShowAbout,
    };
    // Only used by the macOS-only Window menu test.
    use crate::components::{Find, FindNext, FindPrevious, Replace, ReplaceAll};
    #[cfg(target_os = "macos")]
    use crate::components::{SelectNextWindow, SelectPreviousWindow};
    use crate::i18n::I18nManager;
    use crate::theme::ThemeManager;
    use gpui::{MenuItem, TestAppContext};
    use std::path::PathBuf;

    fn action_name(item: &MenuItem) -> &str {
        match item {
            MenuItem::Action { name, .. } => name.as_ref(),
            _ => panic!("expected action menu item"),
        }
    }

    fn submenu(item: &MenuItem) -> &gpui::Menu {
        match item {
            MenuItem::Submenu(menu) => menu,
            _ => panic!("expected submenu item"),
        }
    }

    #[test]
    fn applescript_string_literal_escapes_special_characters() {
        assert_eq!(
            applescript_string_literal(
                r#"/Applications/Velotype "Test".app/Contents/MacOS/velotype"#
            ),
            r#""/Applications/Velotype \"Test\".app/Contents/MacOS/velotype""#
        );
        assert_eq!(
            applescript_string_literal(r#"/Applications/O'Brien\Velotype.app"#),
            r#""/Applications/O'Brien\\Velotype.app""#
        );
    }

    // On macOS the menu bar is:
    //   [Velotype app menu, File, Edit, Export, Language, Theme, Workspace, Window, Help]
    // On other platforms:
    //   [File, Edit, Export, Language, Theme, Workspace, Help]
    // The macOS-only "Window" menu is inserted just before Help.
    #[cfg(target_os = "macos")]
    const EDIT_IDX: usize = 2;
    #[cfg(not(target_os = "macos"))]
    const EDIT_IDX: usize = 1;

    #[cfg(target_os = "macos")]
    const EXPORT_IDX: usize = 3;
    #[cfg(not(target_os = "macos"))]
    const EXPORT_IDX: usize = 2;

    #[cfg(target_os = "macos")]
    const LANGUAGE_IDX: usize = 4;
    #[cfg(not(target_os = "macos"))]
    const LANGUAGE_IDX: usize = 3;

    #[cfg(target_os = "macos")]
    const THEME_IDX: usize = 5;
    #[cfg(not(target_os = "macos"))]
    const THEME_IDX: usize = 4;

    #[cfg(target_os = "macos")]
    const WORKSPACE_IDX: usize = 6;
    #[cfg(not(target_os = "macos"))]
    const WORKSPACE_IDX: usize = 5;

    #[cfg(target_os = "macos")]
    const WINDOW_IDX: usize = 7;

    #[cfg(target_os = "macos")]
    const HELP_IDX: usize = 8;
    #[cfg(not(target_os = "macos"))]
    const HELP_IDX: usize = 6;

    #[test]
    fn build_menus_puts_find_and_replace_in_the_edit_menu() {
        let theme_manager = ThemeManager::default();
        let i18n_manager = I18nManager::default();
        let menus = build_menus(&theme_manager, &i18n_manager, &[]);

        let edit = &menus[EDIT_IDX];
        assert_eq!(edit.name.to_string(), "Edit");
        assert_eq!(edit.items.len(), 6);
        assert_eq!(action_name(&edit.items[0]), "Find");
        assert_eq!(action_name(&edit.items[1]), "Find Next");
        assert_eq!(action_name(&edit.items[2]), "Find Previous");
        assert!(matches!(edit.items[3], MenuItem::Separator));
        assert_eq!(action_name(&edit.items[4]), "Replace…");
        assert_eq!(action_name(&edit.items[5]), "Replace All");

        match &edit.items[0] {
            MenuItem::Action { action, .. } => assert!(action.as_any().is::<Find>()),
            _ => panic!("expected find action item"),
        }
        match &edit.items[1] {
            MenuItem::Action { action, .. } => assert!(action.as_any().is::<FindNext>()),
            _ => panic!("expected find next action item"),
        }
        match &edit.items[2] {
            MenuItem::Action { action, .. } => assert!(action.as_any().is::<FindPrevious>()),
            _ => panic!("expected find previous action item"),
        }
        match &edit.items[4] {
            MenuItem::Action { action, .. } => assert!(action.as_any().is::<Replace>()),
            _ => panic!("expected replace action item"),
        }
        match &edit.items[5] {
            MenuItem::Action { action, .. } => assert!(action.as_any().is::<ReplaceAll>()),
            _ => panic!("expected replace all action item"),
        }
    }

    #[test]
    fn build_menus_uses_english_fallback_by_default() {
        let theme_manager = ThemeManager::default();
        let i18n_manager = I18nManager::default();
        let menus = build_menus(&theme_manager, &i18n_manager, &[]);

        let menu_names = menus
            .iter()
            .map(|menu| menu.name.to_string())
            .collect::<Vec<_>>();

        #[cfg(target_os = "macos")]
        assert_eq!(
            menu_names,
            vec![
                "Velotype",
                "File",
                "Edit",
                "Export",
                "Language",
                "Theme",
                "Workspace",
                "Window",
                "Help"
            ]
        );
        #[cfg(not(target_os = "macos"))]
        assert_eq!(
            menu_names,
            vec![
                "File",
                "Edit",
                "Export",
                "Language",
                "Theme",
                "Workspace",
                "Help"
            ]
        );

        // New Window belongs with file operations on macOS and remains the
        // first File menu item on other platforms.
        #[cfg(target_os = "macos")]
        assert_eq!(action_name(&menus[1].items[0]), "New Window");
        #[cfg(not(target_os = "macos"))]
        assert_eq!(action_name(&menus[0].items[0]), "New Window");

        // Open Recent File submenu location differs by platform.
        #[cfg(target_os = "macos")]
        assert_eq!(
            submenu(&menus[1].items[4]).name.to_string(),
            "Open Recent File"
        );
        #[cfg(not(target_os = "macos"))]
        assert_eq!(
            submenu(&menus[0].items[4]).name.to_string(),
            "Open Recent File"
        );

        // Close Window is colocated with New Window in the File menu.
        #[cfg(target_os = "macos")]
        assert_eq!(action_name(&menus[1].items[1]), "Close Window");
        #[cfg(not(target_os = "macos"))]
        assert_eq!(action_name(&menus[0].items[1]), "Close Window");

        // Preferences location differs by platform.
        #[cfg(target_os = "macos")]
        assert_eq!(action_name(&menus[0].items[0]), "Preferences");
        #[cfg(not(target_os = "macos"))]
        assert_eq!(action_name(&menus[0].items[5]), "Preferences");

        assert_eq!(action_name(&menus[EXPORT_IDX].items[0]), "HTML");
        assert_eq!(action_name(&menus[EXPORT_IDX].items[1]), "PDF");
        assert_eq!(action_name(&menus[LANGUAGE_IDX].items[0]), "简体中文");
        assert_eq!(
            action_name(&menus[LANGUAGE_IDX].items[1]),
            "\u{2713} English"
        );
        assert_eq!(
            action_name(&menus[WORKSPACE_IDX].items[0]),
            "Toggle Workspace"
        );
    }

    #[test]
    fn build_menus_uses_chinese_language_when_selected() {
        let theme_manager = ThemeManager::default();
        let i18n_manager = I18nManager::new_with_language_id("zh-CN");
        let menus = build_menus(&theme_manager, &i18n_manager, &[]);

        #[cfg(target_os = "macos")]
        assert_eq!(
            submenu(&menus[1].items[4]).name.to_string(),
            i18n_manager.strings().menu_open_recent_file.as_str()
        );
        #[cfg(not(target_os = "macos"))]
        assert_eq!(
            submenu(&menus[0].items[4]).name.to_string(),
            i18n_manager.strings().menu_open_recent_file.as_str()
        );

        let menu_names = menus
            .iter()
            .map(|menu| menu.name.to_string())
            .collect::<Vec<_>>();

        #[cfg(target_os = "macos")]
        assert_eq!(
            menu_names,
            // "Window" is intentionally not localized: AppKit detects the
            // system window menu by its literal name.
            vec![
                "Velotype",
                "文件",
                "编辑",
                "导出",
                "语言",
                "主题",
                "工作区",
                "Window",
                "帮助"
            ]
        );
        #[cfg(not(target_os = "macos"))]
        assert_eq!(
            menu_names,
            vec!["文件", "编辑", "导出", "语言", "主题", "工作区", "帮助"]
        );

        #[cfg(target_os = "macos")]
        assert_eq!(action_name(&menus[1].items[0]), "新建窗口");
        #[cfg(not(target_os = "macos"))]
        assert_eq!(action_name(&menus[0].items[0]), "新建窗口");
        assert_eq!(action_name(&menus[EXPORT_IDX].items[0]), "HTML");
        assert_eq!(action_name(&menus[EXPORT_IDX].items[1]), "PDF");
        assert_eq!(
            action_name(&menus[LANGUAGE_IDX].items[0]),
            "\u{2713} 简体中文"
        );
        assert_eq!(action_name(&menus[LANGUAGE_IDX].items[1]), "English");
        assert_eq!(action_name(&menus[WORKSPACE_IDX].items[0]), "切换工作区");
    }

    #[test]
    fn export_menu_items_dispatch_export_actions() {
        let theme_manager = ThemeManager::default();
        let i18n_manager = I18nManager::default();
        let menus = build_menus(&theme_manager, &i18n_manager, &[]);

        match &menus[EXPORT_IDX].items[0] {
            MenuItem::Action { action, .. } => {
                assert!(action.as_any().is::<ExportHtml>());
            }
            _ => panic!("expected export html action item"),
        }

        match &menus[EXPORT_IDX].items[1] {
            MenuItem::Action { action, .. } => {
                assert!(action.as_any().is::<ExportPdf>());
            }
            _ => panic!("expected export pdf action item"),
        }
    }

    #[test]
    fn language_menu_items_dispatch_select_language_actions() {
        let theme_manager = ThemeManager::default();
        let i18n_manager = I18nManager::default();
        let menus = build_menus(&theme_manager, &i18n_manager, &[]);

        match &menus[LANGUAGE_IDX].items[0] {
            MenuItem::Action { action, .. } => {
                let action = action
                    .as_any()
                    .downcast_ref::<SelectLanguage>()
                    .expect("language item should dispatch SelectLanguage");
                assert_eq!(action.language_id, "zh-CN");
            }
            _ => panic!("expected language action item"),
        }
    }

    #[test]
    fn recent_files_submenu_uses_empty_state_when_history_is_empty() {
        let theme_manager = ThemeManager::default();
        let i18n_manager = I18nManager::default();
        let menus = build_menus(&theme_manager, &i18n_manager, &[]);

        // On macOS: File menu is index 1, Open Recent is item 4 within it.
        // On other platforms: File menu is index 0, Open Recent is item 4.
        #[cfg(target_os = "macos")]
        let recent_menu = submenu(&menus[1].items[4]);
        #[cfg(not(target_os = "macos"))]
        let recent_menu = submenu(&menus[0].items[4]);

        assert_eq!(recent_menu.name.to_string(), "Open Recent File");
        assert_eq!(recent_menu.items.len(), 1);
        assert_eq!(action_name(&recent_menu.items[0]), "No Recent Files");
        match &recent_menu.items[0] {
            MenuItem::Action { action, .. } => {
                assert!(action.as_any().is::<NoRecentFiles>());
            }
            _ => panic!("expected empty recent-file action item"),
        }
    }

    #[test]
    fn recent_files_submenu_dispatches_path_actions() {
        let theme_manager = ThemeManager::default();
        let i18n_manager = I18nManager::default();
        let recent_files = vec![
            PathBuf::from(r"C:\docs\one.md"),
            PathBuf::from(r"D:\notes\two.markdown"),
        ];
        let menus = build_menus(&theme_manager, &i18n_manager, &recent_files);

        #[cfg(target_os = "macos")]
        let recent_menu = submenu(&menus[1].items[4]);
        #[cfg(not(target_os = "macos"))]
        let recent_menu = submenu(&menus[0].items[4]);

        assert_eq!(recent_menu.items.len(), 2);
        assert_eq!(action_name(&recent_menu.items[0]), r"C:\docs\one.md");
        match &recent_menu.items[0] {
            MenuItem::Action { action, .. } => {
                let action = action
                    .as_any()
                    .downcast_ref::<OpenRecentFile>()
                    .expect("recent file should dispatch OpenRecentFile");
                assert_eq!(action.path, r"C:\docs\one.md");
            }
            _ => panic!("expected recent-file action item"),
        }
    }

    #[test]
    fn fallback_menu_routes_window_context_actions_without_app_defer() {
        assert!(super::is_window_context_menu_action(&NewWindow));
        assert!(super::is_window_context_menu_action(&OpenFile));
        assert!(super::is_window_context_menu_action(&OpenPreferences));
        assert!(super::is_window_context_menu_action(&OpenRecentFile {
            path: "notes.md".into(),
        }));
        assert!(super::is_window_context_menu_action(&NoRecentFiles));
        assert!(super::is_window_context_menu_action(&AddLanguageConfig));
        assert!(super::is_window_context_menu_action(&AddThemeConfig));
        assert!(super::is_window_context_menu_action(&SaveDocument));
        assert!(super::is_window_context_menu_action(&QuitApplication));
        assert!(super::is_window_context_menu_action(&CloseWindow));
        assert!(!super::is_window_context_menu_action(&SelectTheme {
            theme_id: "velotype".into(),
        }));
        assert!(!super::is_window_context_menu_action(&SelectLanguage {
            language_id: "en-US".into(),
        }));
    }

    #[test]
    fn config_import_items_are_bottom_menu_actions() {
        let theme_manager = ThemeManager::default();
        let i18n_manager = I18nManager::default();
        let menus = build_menus(&theme_manager, &i18n_manager, &[]);

        let language_items = &menus[LANGUAGE_IDX].items;
        assert!(matches!(
            language_items[language_items.len() - 2],
            MenuItem::Separator
        ));
        assert_eq!(
            action_name(&language_items[language_items.len() - 1]),
            "Add Language Config"
        );
        match &language_items[language_items.len() - 1] {
            MenuItem::Action { action, .. } => {
                assert!(action.as_any().is::<AddLanguageConfig>());
            }
            _ => panic!("expected add language config action item"),
        }

        let theme_items = &menus[THEME_IDX].items;
        assert_eq!(action_name(&theme_items[0]), "\u{2713} Velotype");
        assert_eq!(action_name(&theme_items[1]), "Velotype Light");
        assert!(matches!(
            theme_items[theme_items.len() - 2],
            MenuItem::Separator
        ));
        assert_eq!(
            action_name(&theme_items[theme_items.len() - 1]),
            "Add Theme Config"
        );
        match &theme_items[0] {
            MenuItem::Action { action, .. } => {
                assert!(action.as_any().is::<SelectTheme>());
            }
            _ => panic!("expected select theme action item"),
        }
        match &theme_items[theme_items.len() - 1] {
            MenuItem::Action { action, .. } => {
                assert!(action.as_any().is::<AddThemeConfig>());
            }
            _ => panic!("expected add theme config action item"),
        }
    }

    #[test]
    fn theme_menu_marks_selected_builtin_light_theme() {
        let mut theme_manager = ThemeManager::default();
        assert!(theme_manager.set_theme_by_id("velotype-light"));
        let i18n_manager = I18nManager::default();
        let menus = build_menus(&theme_manager, &i18n_manager, &[]);
        let theme_items = &menus[THEME_IDX].items;

        assert_eq!(action_name(&theme_items[0]), "Velotype");
        assert_eq!(action_name(&theme_items[1]), "\u{2713} Velotype Light");
        match &theme_items[1] {
            MenuItem::Action { action, .. } => {
                let action = action
                    .as_any()
                    .downcast_ref::<SelectTheme>()
                    .expect("light theme item should dispatch SelectTheme");
                assert_eq!(action.theme_id, "velotype-light");
            }
            _ => panic!("expected light theme action item"),
        }
    }

    #[test]
    fn help_menu_first_item_is_check_for_updates() {
        let theme_manager = ThemeManager::default();
        let i18n_manager = I18nManager::default();
        let menus = build_menus(&theme_manager, &i18n_manager, &[]);
        let help_items = &menus[HELP_IDX].items;

        match &help_items[0] {
            MenuItem::Action { action, .. } => {
                assert!(action.as_any().is::<CheckForUpdates>());
            }
            _ => panic!("expected check updates action item"),
        }
        assert!(matches!(help_items[1], MenuItem::Separator));
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn window_menu_sits_before_help_and_cycles_windows_on_macos() {
        let theme_manager = ThemeManager::default();
        let i18n_manager = I18nManager::default();
        let menus = build_menus(&theme_manager, &i18n_manager, &[]);

        // The name must stay the literal "Window" so AppKit registers it as the
        // system window menu, and it must sit directly before Help.
        assert_eq!(menus[WINDOW_IDX].name.to_string(), "Window");
        assert_eq!(WINDOW_IDX + 1, HELP_IDX);

        let window_items = &menus[WINDOW_IDX].items;
        match &window_items[0] {
            MenuItem::Action { action, .. } => {
                assert!(action.as_any().is::<SelectNextWindow>());
            }
            _ => panic!("expected select next window action item"),
        }
        match &window_items[1] {
            MenuItem::Action { action, .. } => {
                assert!(action.as_any().is::<SelectPreviousWindow>());
            }
            _ => panic!("expected select previous window action item"),
        }
    }

    #[test]
    #[cfg(not(target_os = "macos"))]
    fn help_menu_contains_update_and_about_only() {
        let theme_manager = ThemeManager::default();
        let i18n_manager = I18nManager::default();
        let menus = build_menus(&theme_manager, &i18n_manager, &[]);
        let help_items = &menus[HELP_IDX].items;

        assert_eq!(help_items.len(), 3);
        match &help_items[2] {
            MenuItem::Action { action, .. } => {
                assert!(action.as_any().is::<ShowAbout>());
            }
            _ => panic!("expected about action item"),
        }
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn help_menu_contains_cli_and_about_on_macos() {
        let theme_manager = ThemeManager::default();
        let i18n_manager = I18nManager::default();
        let menus = build_menus(&theme_manager, &i18n_manager, &[]);
        let help_items = &menus[HELP_IDX].items;

        // CheckForUpdates, separator, Install/Uninstall CLI, separator, About
        assert_eq!(help_items.len(), 5);
        assert!(matches!(help_items[3], MenuItem::Separator));
        match &help_items[4] {
            MenuItem::Action { action, .. } => {
                assert!(action.as_any().is::<ShowAbout>());
            }
            _ => panic!("expected about action item"),
        }
    }

    #[gpui::test]
    async fn activate_existing_window_for_file_focuses_already_open_document(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            I18nManager::init(cx);
            ThemeManager::init(cx);
            crate::components::init(cx);
        });

        // A path need not exist on disk: both windows share the same literal
        // path, so canonicalization falls back to an identical equal value.
        let path = std::env::temp_dir().join("velotype-activate-existing-missing.md");

        let first_window =
            cx.update(|cx| super::open_editor_window(cx, "doc".to_string(), Some(path.clone())));
        cx.run_until_parked();
        let second_window =
            cx.update(|cx| super::open_editor_window(cx, "other".to_string(), None));
        cx.run_until_parked();

        assert_eq!(cx.update(|cx| cx.windows().len()), 2);
        let active = cx.update(|cx| cx.active_window().expect("window should be active"));
        assert_eq!(active.window_id(), second_window.window_id());

        assert!(cx.update(|cx| super::activate_existing_window_for_file(cx, &path)));
        let active = cx.update(|cx| cx.active_window().expect("window should be active"));
        assert_eq!(active.window_id(), first_window.window_id());
        assert_ne!(active.window_id(), second_window.window_id());

        // A path no window is showing does not activate anything.
        let other_path = std::env::temp_dir().join("velotype-activate-existing-other.md");
        assert!(!cx.update(|cx| super::activate_existing_window_for_file(cx, &other_path)));
        let still_active = cx.update(|cx| cx.active_window().expect("window should be active"));
        assert_eq!(still_active.window_id(), first_window.window_id());
    }
}
