# gpui-webview 0.13.0, patched

A copy of `crates/webview` of [GPUI Kit](https://github.com/longbridge/gpui-component) at revision
`67b36e114e8c0a9b84f30719ade0d307207598a5` (Apache-2.0, see `LICENSE-APACHE`), used through
`[patch]` in the workspace's `Cargo.toml`.

## What differs

For the window zoom of `vendor/gpui-pre-macos`: `set_geometry` places the native view in points,
and clicks forwarded from the page are given in GPUI's pixels.

For pages that run inside the chat: `set_clipped_geometry` (with `unclip` and `set_clickable`) holds
the native view in a clipping view on macOS, which takes no clicks until it is told to. The element then places nothing and takes no hitbox,
so the wheel reaches what lies below. `take_wheel` says how far the user turned the wheel over
such a page, seen by the host and not by the page. Its tests:
`cargo test -p gpui-webview`.
