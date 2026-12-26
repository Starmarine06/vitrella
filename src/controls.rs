//! Native dialogs, menus and the file picker for the controls that Servo hands to the host.
//!
//! Every function here blocks until the user answers. The library calls them only after
//! Servo's callbacks have returned, so a modal loop never runs inside the engine.

use std::ffi::c_void;
use std::iter::once;
use std::path::PathBuf;
use std::ptr::null;

use servo::{ContextMenuAction, ContextMenuItem, FilterPattern, SelectElementOptionOrOptgroup};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::Window;

type Hwnd = *mut c_void;

#[repr(C)]
struct Point {
    x: i32,
    y: i32,
}

const MB_OK: u32 = 0x0000;
const MB_OKCANCEL: u32 = 0x0001;
const MB_ICONQUESTION: u32 = 0x0020;
const MB_ICONINFORMATION: u32 = 0x0040;
const MB_SETFOREGROUND: u32 = 0x0001_0000;
const IDOK: i32 = 1;
const MF_STRING: u32 = 0x0000;
const MF_GRAYED: u32 = 0x0001;
const MF_SEPARATOR: u32 = 0x0800;
const TPM_RIGHTBUTTON: u32 = 0x0002;
const TPM_RETURNCMD: u32 = 0x0100;
const TPM_NONOTIFY: u32 = 0x0080;

#[link(name = "user32")]
unsafe extern "system" {
    fn MessageBoxW(window: Hwnd, text: *const u16, caption: *const u16, kind: u32) -> i32;
    fn CreatePopupMenu() -> *mut c_void;
    fn AppendMenuW(menu: *mut c_void, flags: u32, id: usize, text: *const u16) -> i32;
    fn TrackPopupMenu(
        menu: *mut c_void,
        flags: u32,
        x: i32,
        y: i32,
        reserved: i32,
        window: Hwnd,
        rect: *const c_void,
    ) -> i32;
    fn DestroyMenu(menu: *mut c_void) -> i32;
    fn SetForegroundWindow(window: Hwnd) -> i32;
    fn ClientToScreen(window: Hwnd, point: *mut Point) -> i32;
}

fn hwnd(window: &Window) -> Hwnd {
    match window.window_handle().map(|handle| handle.as_raw()) {
        Ok(RawWindowHandle::Win32(handle)) => handle.hwnd.get() as Hwnd,
        _ => std::ptr::null_mut(),
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(once(0)).collect()
}

/// Shows an alert. The title names the site, so a page cannot pass itself off as the browser.
pub fn alert(window: &Window, site: &str, message: &str) {
    message_box(window, site, message, MB_OK | MB_ICONINFORMATION);
}

/// Shows OK and Cancel. Returns true for OK.
pub fn confirm(window: &Window, site: &str, message: &str) -> bool {
    message_box(window, site, message, MB_OKCANCEL | MB_ICONQUESTION) == IDOK
}

fn message_box(window: &Window, site: &str, message: &str, kind: u32) -> i32 {
    let title = wide(&format!("{site} says"));
    let text = wide(message);
    // SAFETY: both buffers are NUL-terminated and live until the call returns.
    unsafe { MessageBoxW(hwnd(window), text.as_ptr(), title.as_ptr(), kind | MB_SETFOREGROUND) }
}

/// Shows a popup list for a `<select>` and returns the chosen option's id.
///
/// `anchor` is the client-area point to open at. Group headers are disabled and never chosen.
pub fn choose_option(
    window: &Window,
    anchor: (i32, i32),
    options: &[SelectElementOptionOrOptgroup],
) -> Option<usize> {
    let menu = Menu::new()?;
    // Command id n (1-based) maps to `ids[n - 1]`. Headers use id 0.
    let mut ids = Vec::new();
    for entry in options {
        match entry {
            SelectElementOptionOrOptgroup::Option(option) => {
                ids.push(option.id);
                let flags = if option.is_disabled { MF_GRAYED } else { MF_STRING };
                menu.append(flags, ids.len(), &option.label);
            },
            SelectElementOptionOrOptgroup::Optgroup { label, options } => {
                menu.append(MF_GRAYED, 0, label);
                for option in options {
                    ids.push(option.id);
                    let flags = if option.is_disabled { MF_GRAYED } else { MF_STRING };
                    menu.append(flags, ids.len(), &format!("    {}", option.label));
                }
            },
        }
    }
    let command = menu.track(window, anchor)?;
    ids.get(command.checked_sub(1)?).copied()
}

/// Shows a context menu and returns the chosen action.
pub fn choose_action(
    window: &Window,
    anchor: (i32, i32),
    items: &[ContextMenuItem],
) -> Option<ContextMenuAction> {
    let menu = Menu::new()?;
    let mut actions = Vec::new();
    for item in items {
        match item {
            ContextMenuItem::Item { label, action, enabled } => {
                actions.push(*action);
                let flags = if *enabled { MF_STRING } else { MF_GRAYED };
                menu.append(flags, actions.len(), label);
            },
            ContextMenuItem::Separator => menu.separator(),
        }
    }
    let command = menu.track(window, anchor)?;
    actions.get(command.checked_sub(1)?).copied()
}

/// Opens the file picker. `None` means the user cancelled.
///
/// Only extension filters (`.png`) are honored. Other patterns are ignored.
pub fn pick_files(
    window: &Window,
    filters: &[FilterPattern],
    multiple: bool,
    directory: bool,
) -> Option<Vec<PathBuf>> {
    let mut dialog = rfd::FileDialog::new().set_parent(window);
    let extensions: Vec<&str> = filters.iter().filter_map(|pattern| pattern.0.strip_prefix('.')).collect();
    if !extensions.is_empty() {
        dialog = dialog.add_filter("Accepted files", &extensions);
    }
    if directory {
        dialog.pick_folder().map(|path| vec![path])
    } else if multiple {
        dialog.pick_files()
    } else {
        dialog.pick_file().map(|path| vec![path])
    }
}

/// A popup menu under construction. Destroyed on drop.
struct Menu(*mut c_void);

impl Menu {
    fn new() -> Option<Self> {
        // SAFETY: no arguments. A null result is handled below.
        let menu = unsafe { CreatePopupMenu() };
        (!menu.is_null()).then_some(Self(menu))
    }

    fn append(&self, flags: u32, id: usize, label: &str) {
        let text = wide(label);
        // SAFETY: the menu is live and the label buffer outlives the call.
        unsafe { AppendMenuW(self.0, flags, id, text.as_ptr()) };
    }

    fn separator(&self) {
        // SAFETY: a separator takes no text.
        unsafe { AppendMenuW(self.0, MF_SEPARATOR, 0, null()) };
    }

    /// Shows the menu at `anchor` and returns the chosen command id, if any.
    fn track(&self, window: &Window, anchor: (i32, i32)) -> Option<usize> {
        let window = hwnd(window);
        let mut point = Point { x: anchor.0, y: anchor.1 };
        // SAFETY: the window handle is the one winit created for this process.
        let command = unsafe {
            ClientToScreen(window, &mut point);
            SetForegroundWindow(window);
            TrackPopupMenu(
                self.0,
                TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
                point.x,
                point.y,
                0,
                window,
                null(),
            )
        };
        (command > 0).then_some(command as usize)
    }
}

impl Drop for Menu {
    fn drop(&mut self) {
        // SAFETY: the menu was created by `CreatePopupMenu` and is destroyed only here.
        unsafe { DestroyMenu(self.0) };
    }
}
