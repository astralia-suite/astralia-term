# Backend

Window, buffer, protocol and raw input handling for the Wayland backend. Sources: `src/backend/mod.rs`.

## Frames and buffers

- `Target::prev` must be the last committed buffer at the same size, or null. The renderer copies it when drawing only dirty rows.
- The backend may free buffers only on a size change. A freed last-committed buffer leaves `prev` dangling, so reset `last` with it.
- `Configure` sizes and pointer coordinates are buffer pixels, not logical. The backend multiplies logical values by the fractional scale.
- Push `Frame` on `xdg_surface.configure` when no frame callback is pending. Otherwise the resized frame after an ack never draws.
- Never attach a buffer before the first `xdg_surface.configure` is acked. Compositors kill the client with "xdg_surface has never been configured".

## Protocols

- Optional protocol events need sane fallback defaults, not zero. Some compositors never send `repeat_info`, and `0/0` silently disables key repeat.
- `wl_data_device_manager` is bound at v1, not the newest version. v3+ sends drag-and-drop negotiation events this backend never implements.
- A cancelled selection source is lost only if it's still the current one. Re-claiming cancels our own previous source, which would clear the fresh highlight.
- Arm the `ReadEventsGuard` in `before_poll()` and `read()` it on display readiness. Reading without a guard never pulls socket data, so the loop spins.

## Raw input

- `wl_pointer.axis`, `axis_discrete` and `axis_value120` must be reconciled once per `frame()`, not dispatched individually. A compositor sends only one of the three per scroll, so per-event handling miscounts notches.
- `axis_value120` needs the `wl_seat` bind capped at v8, not v7. Sub-objects inherit the bound version, and a lower cap falls back to deprecated `axis_discrete`.
