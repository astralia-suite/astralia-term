# Build and testing

Cargo features, memory measurement and safe manual testing. Sources: `Cargo.toml`, `build.sh`, `local/bench_rss.sh`.

## Build

- Features `wayland` and `x11` are both default; a build with neither hits a `compile_error!`. Each backend's crates are optional dependencies behind its feature.
- `cargo test` also builds the binary's tests, and the render test loads a real font. Without `monospace` it returns early rather than failing.

## Memory

- Resident binary code counts toward `VmRSS`, about 1 MB here. The release profile uses `opt-level = "s"`, which cost no measurable parser throughput.
- Call `malloc_trim(0)` once setup ends. `x11rb` parses Xcursor themes into ~600 KB that glibc otherwise keeps resident after freeing.
- [x11] Measure X11 memory inside `Xephyr` without a window manager. A tiling compositor resizes the window per launch, and buffers scale with it.
- Compare against the C binary run back to back, not old numbers. Window size and caches shift absolute `VmRSS` by several megabytes.

## Testing

- When a dependency is missing, stop and tell the user. `vttest` is not installed on the dev machine; `cage` and `Xephyr` are.
- Test Wayland with `cage -- target/release/astralia-term`, and capture the desktop with `grim`. Delete captures afterwards: they show the user's whole screen.
- Never `pkill astralia-term`, by name or `-f`, to clean up test instances. It kills the user's instance too; launch with `&`, keep `$!`, kill that PID.
