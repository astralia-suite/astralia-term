# Event loop

The single `epoll` loop, its token dispatch and its timers. Sources: `src/core/event_loop.rs`.

## Dispatch

- The `epoll` loop must never block, even briefly. One loop drives the pty, display and timers, so blocking freezes the terminal.
- Each iteration runs `backend.dispatch_pending()`, `render_hook()`, then `backend.before_poll()` before `wait()`. Otherwise queued display events stall until an unrelated fd wakes the loop.
- A token from a batch may belong to an fd deleted earlier in that batch. Guard on state, as `TOKEN_PTY` checks `pty_watched`.
- `wait()` turns `EINTR` into an empty batch, and the loop continues. Breaking out instead silently exits the process, masquerading as a crash.

## Timers

- The animation timer is armed for the next due frame only, in `App::animate`. It runs again right after a commit, because only images that were drawn are animated.
- Every `Timer` wakeup must call `ack()`. Otherwise the fd stays readable and the loop spins on it forever.
