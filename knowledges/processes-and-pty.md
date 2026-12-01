# Processes and the pty

Spawning the shell, reaping it and writing to the pty. Sources: `src/core/pty.rs`.

## Child process

- Never allocate in a forked child before `exec()`; `Pty::spawn` builds argv, envp and the shell path first. `fork()` can copy a lock held by another thread, deadlocking the child.
- Ignoring `SIGCHLD` and calling `waitpid()` cannot coexist. Ignoring lets the kernel auto-reap and breaks exit codes, so `SIGCHLD` goes through `signalfd`.
- `child_env()` must drop terminal and editor identification variables such as `TERM_PROGRAM`, `NVIM` and `KITTY_`. Otherwise they leak from the launcher into every shell and break its checks.
- The child resets the signal mask and dispositions before `exec`. The parent blocks `SIGCHLD`/`SIGTERM`/`SIGINT` for `signalfd`, and children inherit that mask.

## Pty

- `Pty::write` must buffer and the app must watch `EPOLLOUT` while `pending()`. A blocking write deadlocks when the child is blocked writing output back.
