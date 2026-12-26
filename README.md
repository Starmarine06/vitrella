# vitrella

**A web view for your Rust app, without Chromium.**

vitrella puts web pages inside a Windows desktop app using [Servo](https://servo.org), an engine
written in Rust. The API will feel familiar if you have used `wry`.

## Why try it

- **No Chromium and no WebView2 runtime.** The engine is built into your app.
- **A small, friendly API.** Load pages, run scripts, serve your own files under `app://` and
  exchange messages with the page.
- **Locked down by default.** Navigation is limited to the sites you allow, and messages from a
  page are checked before your code sees them.
- **Direct3D or OpenGL.** Build with `angle` to draw through Direct3D.
- **Open source**, under MPL 2.0.

## Before you use it: safety

**Experimental. Show only pages you wrote and ship yourself.**

- **Do not load untrusted websites.** There is **no sandbox**: a bug in the engine runs with your
  user's rights and can read their files. The multiprocess switch limits crashes, not attacks.
- **Do not handle passwords, payments or personal data** through it yet.
- **Keep `with_allowed_origins` as narrow as you can**, and treat every message from a page as
  untrusted input.
- **Do not load pages over connections whose certificate can fail** (see Known gaps).
- **Test it in your own app** before shipping. It has not been compared with WebView2 for speed
  or memory, and several controls are missing.

## Build

    cargo build --release                    # OpenGL
    cargo build --release --features angle   # Direct3D

Building needs LLVM for libclang (set `LIBCLANG_PATH`). With `angle`, `libEGL.dll` and
`libGLESv2.dll` must sit next to the exe; they are in `target/release/build/mozangle-*/out`.
Tests: `cargo test --release`.

It is not on crates.io, so depend on it with `git`. Copy the `[patch.crates-io]` section of
`Cargo.toml` into your own project (pointing at these vendored crates), or the fixes are lost.

## API

```rust
use vitrella::{Builder, Url, init_process};

fn main() {
    init_process(); // first, before anything else; content processes exit inside it
    // ...create a winit event loop and window (Arc<Window>)...
    let webview = Builder::new(Url::parse("app://localhost/index.html").unwrap())
        .with_allowed_origins(["app://localhost"])        // default: site of the first URL
        .with_asset_dir("app", "ui")                      // serve ./ui under app://
        .with_initialization_script("console.log('hi')")  // runs in every frame first
        .with_ipc_handler(|text, page| {                  // window.ipc.postMessage(text)
            page.evaluate_script(&format!("window.onHostMessage?.({text:?})"));
        })
        .with_document_title_changed_handler(|title| println!("title: {title}"))
        .build(window, move || {
            let _ = proxy.send_event(()); // wakes the loop, which calls pump()
        });
    // Event loop: on each window event call webview.handle_window_event(&event),
    // and on each waker call webview.pump().
}
```

- `WebView::load_url`, `evaluate_script`, `pump`, `handle_window_event`, `memory_report`.
- Drop order: drop the `WebView` before the window. Dropping it shuts the engine down and waits for
  Servo to finish.
- `Builder::build` panics on an invalid asset scheme. Everything else reports through the console
  or the handlers.

### IPC

`window.ipc.postMessage(text)` exists only in the top document. Frames get no `window.ipc`. The
host accepts a message only when it carries that view's token and the top page is in the allowed
list. Pages cannot learn the token: it is stored in the injected script's closure. A frame that
forges a console message without the token is rejected.

### Navigation and files

- Navigations to sites outside the allowed list are denied. `about:` URLs always pass.
- A patched `servo-net` (`vendor/servo-net`, marked `vitrella` in `file.rs`) refuses:
  - any `file:` load whose host is remote (UNC paths such as `file://server/share`), and
  - any `file:` load initiated by an `http:` or `https:` page.
  Loads from opaque origins (sandboxed frames, `data:` pages) are not covered. See the gaps below.
- `with_asset_dir` serves files under a fixed folder. Traversal, absolute paths and links that leave
  the folder return 404.

### Controls

| Control | How it works |
|---|---|
| `alert()`, `confirm()` | Native message box. The title shows the page's site, so a page cannot pass itself off as the browser. |
| `prompt()` | Not supported. The page gets `null`. |
| `<select>`, right-click menu | Native popup menu, opened at the element. |
| `<input type=file>` | System open dialog (extension filters only, such as `.png`). |
| `<input type=color>` | Not supported. The control closes without a value. |
| IME (Japanese, Chinese, etc.) | Preedit and commit go to the page. The candidate window follows the caret. Not tested with a real IME yet. |
| Clipboard (Ctrl+C/V) | Servo's clipboard delegate (the `clipboard` feature). `navigator.clipboard` stays off. |

Dialogs and menus are modal. They open after Servo's callback returns, so the event loop waits for
the user, as it does for a native browser's alert.

## Switches (environment variables)

| Variable | Effect |
|---|---|
| `VITRELLA_DISCRETE_GPU` | ANGLE only: use the discrete GPU. Less system RAM, much slower start |
| `VITRELLA_MULTIPROCESS` | Example app: run page scripts in a separate process. Uses a job object, so processes the app spawns also end with it |
| `VITRELLA_STOCK` | Servo's default thread pools and caches |
| `VITRELLA_NOSVGFIX` | Turn off the SVG style workaround |
| `VITRELLA_TRACE` | Print startup timings |
| `VITRELLA_MEMORY_REPORT` | Example app: print Servo's memory report about 6 seconds after `ready` |
| `VITRELLA_WR_TILE`, `_WR_CACHE`, `_WR_SURFACE`, `_WR_UPLOAD` | Measurement knobs for WebRender tile and texture sizes (`vendor/servo-paint`). Leave unset in apps |

## Known gaps

Not done, or known to be wrong:

- **Sandbox.** No process isolation. Multiprocess is not a security boundary.
- **Certificate error page (H5).** The engine's error page still embeds its override secret, and the
  override handler is still reachable. This library cannot change that without a patch to the engine
  itself. Until fixed, do not load pages over connections whose certificate can fail.
- **Opaque-origin file reads.** Sandboxed iframes and `data:` pages can still ask for local files
  through `file:` subresources. Remote (UNC) paths are refused everywhere.
- **Prompt, colour picker.** Not implemented (see the controls table).
- **Multiple windows.** The library builds one engine per view. Sharing one engine across windows
  needs a refactor (an `Engine` type). Not done.
- **Dropdown multi-select.** `<select multiple>` opens a single-choice menu.
- **Text inside some SVG drawings is missing** (SVG workaround in `src/svg_styles.js`).
- **Vendored crates.** `vendor/surfman` picks the integrated GPU, `vendor/servo-paint` adds the
  measurement knobs, and `vendor/servo-net` adds the `file:` guard. Each is a patched copy of a
  published 0.9 crate, and each needs a rebuild of the engine when changed.
- **Not measured.** Startup, RAM and CPU have not been compared with WebView2 for this build.

## Licence

Mozilla Public License 2.0. See `LICENSE` and `NOTICE.md`.
