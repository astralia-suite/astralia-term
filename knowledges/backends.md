# Backends

Window, buffer, protocol and raw input handling for each display backend. Sources: `src/backend/mod.rs`, `src/backend/wayland.rs`, `src/backend/x11.rs`.

## Frames and buffers

- `Target::prev` must be the last committed buffer at the same size, or null. The renderer copies it when drawing only dirty rows.
- Backends may free buffers only on a size change. A freed last-committed buffer leaves `prev` dangling, so reset `last` with it.
- `Configure` sizes and pointer coordinates are buffer pixels, not logical. Wayland multiplies logical values by the fractional scale.
- [wayland] Push `Frame` on `xdg_surface.configure` when no frame callback is pending. Otherwise the resized frame after an ack never draws.
- [wayland] Never attach a buffer before the first `xdg_surface.configure` is acked. Compositors kill the client with "xdg_surface has never been configured".
- [x11] There is no frame callback, so `commit` arms a 60 Hz `timerfd`. MIT-SHM completion events are what mark buffers free again.

## Protocols

- [wayland] Optional protocol events need sane fallback defaults, not zero. Some compositors never send `repeat_info`, and `0/0` silently disables key repeat.
- [wayland] `wl_data_device_manager` is bound at v1, not the newest version. v3+ sends drag-and-drop negotiation events this backend never implements.
- [wayland] A cancelled selection source is lost only if it's still the current one. Re-claiming cancels our own previous source, which would clear the fresh highlight.
- [wayland] Arm the `ReadEventsGuard` in `before_poll()` and `read()` it on display readiness. Reading without a guard never pulls socket data, so the loop spins.
- [x11] `xkbcommon`'s `keymap_new_from_device` wraps a null pointer without checking. Check `get_raw_ptr()` and `forget` a null one, or dropping it crashes.
- [x11] Select XKB MapNotify through `select_all`. `x11rb` derives `affect_which` from detail fields, and MapNotify has none.

## Raw input

- [wayland] `wl_pointer.axis`, `axis_discrete` and `axis_value120` must be reconciled once per `frame()`, not dispatched individually. A compositor sends only one of the three per scroll, so per-event handling miscounts notches.
- [wayland] `axis_value120` needs the `wl_seat` bind capped at v8, not v7. Sub-objects inherit the bound version, and a lower cap falls back to deprecated `axis_discrete`.
- [x11] A held key sends release+press pairs, since detectable autorepeat is not enabled. Collapse them into one `Repeat` by peeking the next event's timestamp, not with the XKB extension.
