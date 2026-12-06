---
name: computer-use-macos-core-graphics-025
description: The macOS build of deepseek-code-computer-use fails at HEAD because core-graphics 0.25 gates post_to_pid/new_scroll_event behind features and moved the window constants.
metadata:
  type: project
---

## Symptom

`cargo build --release -p deepseek-code-cli` on macOS failed to compile
`deepseek-code-computer-use` with E0432/E0603 for `kCGNullWindowID` and the
`kCGWindowList*` constants imported from `core_graphics::display`, E0308 at
`capture_mac_window_png` (`*mut CGImage` treated as `Option`), and E0599 for
`CGEvent::post_to_pid` / `CGEvent::new_scroll_event`.

## Cause

The crate declared `core-graphics = "0.25"` without the `elcapitan` and
`highsierra` features, and the code still used the 0.23 API shape: window
constants now live in `core_graphics::window`, `CGWindowListCreateImage`
returns a raw `*mut CGImage`, and wrapping it with `CGImage::from_ptr` needs
the `ForeignType` trait from `foreign-types-shared`.

## Fix

- Depend on `core-graphics = { version = "0.25", features = ["elcapitan", "highsierra"] }`.
- Import the window constants from `core_graphics::window` and keep
  `CGPoint`/`CGRect`/`CGSize`/`CGWindowList*` from `core_graphics::display`.
- After the null check, wrap the pointer with `CGImage::from_ptr(img)` and
  add `foreign-types-shared = "0.3"` plus `use foreign_types_shared::ForeignType`.
  This adds one dependency line to `Cargo.lock`, so build without `--locked`
  once (the crate versions are already in the lock).

## Verification

`cargo build --release -p deepseek-code-cli` exited 0; the installed
`/usr/local/bin/dcl` SHA-256 matched `target/release/dcl`; `dcl --version`,
`dcl applet head` and a `dcl brush` pipeline all ran.
