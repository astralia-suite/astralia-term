//! Pseudo-terminal and child process. Port of `pty.c`, except that argv,
//! the environment and the shell path are built before `fork`, so the child
//! only makes async-signal-safe calls. Writes are buffered: `write()` keeps
//! what the pty didn't take, and the caller watches `EPOLLOUT` while
//! `pending()` is true.
use std::ffi::{CStr, CString, OsString};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;

// Vars by which a parent terminal or editor identifies itself, plus the
// size vars that would go stale
const SCRUB_PREFIXES: [&str; 12] = [
    "TERM_PROGRAM",
    "TERMINAL_EMULATOR",
    "NVIM",
    "VIM",
    "KITTY_",
    "WEZTERM_",
    "GHOSTTY_",
    "ALACRITTY_",
    "ITERM_",
    "VTE_",
    "KONSOLE_",
    "WT_",
];
const SCRUB_EXACT: [&str; 5] = ["TERM", "COLORTERM", "COLUMNS", "LINES", "TERMCAP"];

fn child_env(term_env: &str) -> Vec<CString> {
    let mut env: Vec<CString> = std::env::vars_os()
        .filter(|(k, _)| {
            let k = k.as_bytes();
            !SCRUB_PREFIXES.iter().any(|p| k.starts_with(p.as_bytes()))
                && !SCRUB_EXACT.iter().any(|e| k == e.as_bytes())
        })
        .filter_map(|(k, v)| {
            let mut kv = k.into_encoded_bytes();
            kv.push(b'=');
            kv.extend_from_slice(v.as_bytes());
            CString::new(kv).ok()
        })
        .collect();
    env.push(CString::new(format!("TERM={term_env}")).unwrap_or_default());
    env.push(c"COLORTERM=truecolor".into());
    env
}

fn default_shell() -> CString {
    if let Some(s) = std::env::var_os("SHELL").filter(|s| !s.is_empty()) {
        if let Ok(s) = CString::new(s.into_encoded_bytes()) {
            return s;
        }
    }
    // SAFETY: getpwuid's result is read before any other passwd call
    unsafe {
        let pw = libc::getpwuid(libc::getuid());
        if !pw.is_null() && !(*pw).pw_shell.is_null() && *(*pw).pw_shell != 0 {
            return CStr::from_ptr((*pw).pw_shell).into();
        }
    }
    c"/bin/sh".into()
}

fn ptr_array(v: &[CString]) -> Vec<*const libc::c_char> {
    v.iter()
        .map(|s| s.as_ptr())
        .chain(std::iter::once(std::ptr::null()))
        .collect()
}

pub struct Pty {
    master: OwnedFd,
    pub pid: libc::pid_t, // -1 once reaped
    wbuf: Vec<u8>,
}

impl Pty {
    /// Spawns `argv` (or `$SHELL`, the passwd shell, `/bin/sh`) on a new pty.
    pub fn spawn(
        argv: Option<&[OsString]>,
        term_env: &str,
        cols: i32,
        rows: i32,
        width_px: i32,
        height_px: i32,
    ) -> io::Result<Pty> {
        let args: Vec<CString> = match argv {
            Some(a) => a
                .iter()
                .map(|s| CString::new(s.as_bytes()))
                .collect::<Result<_, _>>()?,
            None => vec![default_shell()],
        };
        let use_path = argv.is_some();
        let env = child_env(term_env);
        let argp = ptr_array(&args);
        let envp = ptr_array(&env);

        // SAFETY: plain syscalls; the master fd is owned from here on
        let master = unsafe {
            let fd = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC);
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            OwnedFd::from_raw_fd(fd)
        };
        let mut name = [0 as libc::c_char; 64];
        // SAFETY: name is large enough for ptsname_r's bound
        unsafe {
            if libc::grantpt(master.as_raw_fd()) < 0 || libc::unlockpt(master.as_raw_fd()) < 0 {
                return Err(io::Error::last_os_error());
            }
            let r = libc::ptsname_r(master.as_raw_fd(), name.as_mut_ptr(), name.len());
            if r != 0 {
                return Err(io::Error::from_raw_os_error(r));
            }
        }

        let mut pty = Pty {
            master,
            pid: -1,
            wbuf: Vec::new(),
        };
        pty.resize(cols, rows, width_px, height_px);

        // SAFETY: the child only calls async-signal-safe functions on data
        // prepared above, then execs or _exits
        let pid = unsafe { libc::fork() };
        if pid < 0 {
            return Err(io::Error::last_os_error());
        }
        if pid == 0 {
            unsafe { child_exec(name.as_ptr(), &argp, &envp, use_path) }
        }

        // SAFETY: fcntl on our own fd
        unsafe {
            let fd = pty.master.as_raw_fd();
            let flags = libc::fcntl(fd, libc::F_GETFL);
            if flags < 0 || libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
                astralia::log_err!(
                    "pty",
                    "failed to make pty non-blocking: {}",
                    io::Error::last_os_error()
                );
            }
        }
        pty.pid = pid;
        Ok(pty)
    }

    pub fn fd(&self) -> RawFd {
        self.master.as_raw_fd()
    }

    pub fn resize(&self, cols: i32, rows: i32, width_px: i32, height_px: i32) {
        let ws = libc::winsize {
            ws_row: rows as u16,
            ws_col: cols as u16,
            ws_xpixel: width_px as u16,
            ws_ypixel: height_px as u16,
        };
        // SAFETY: ws outlives the call
        if unsafe { libc::ioctl(self.fd(), libc::TIOCSWINSZ, &ws) } < 0 {
            astralia::log_err!("pty", "TIOCSWINSZ failed: {}", io::Error::last_os_error());
        }
    }

    /// Reads into `buf`: `Ok(0)` is EOF/EIO (the slave side closed), and
    /// `WouldBlock` means drained.
    pub fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            // SAFETY: reads at most buf.len() bytes into buf
            let n = unsafe { libc::read(self.fd(), buf.as_mut_ptr().cast(), buf.len()) };
            if n >= 0 {
                return Ok(n as usize);
            }
            let e = io::Error::last_os_error();
            match e.kind() {
                io::ErrorKind::Interrupted => continue,
                io::ErrorKind::WouldBlock => return Err(e),
                _ => return Ok(0), // EIO: same as EOF
            }
        }
    }

    /// Queues `data` and writes as much of the queue as the pty takes.
    pub fn write(&mut self, data: &[u8]) {
        self.wbuf.extend_from_slice(data);
        self.flush();
    }

    pub fn flush(&mut self) {
        let mut done = 0;
        while done < self.wbuf.len() {
            let rest = &self.wbuf[done..];
            // SAFETY: writes from a live slice
            let n = unsafe { libc::write(self.fd(), rest.as_ptr().cast(), rest.len()) };
            if n >= 0 {
                done += n as usize;
                continue;
            }
            match io::Error::last_os_error().kind() {
                io::ErrorKind::Interrupted => continue,
                io::ErrorKind::WouldBlock => break,
                _ => {
                    done = self.wbuf.len(); // child is gone; drop it
                    break;
                }
            }
        }
        self.wbuf.drain(..done);
    }

    /// Bytes are waiting for the pty to become writable.
    pub fn pending(&self) -> bool {
        !self.wbuf.is_empty()
    }

    /// Drops queued bytes, once the pty is no longer watched.
    pub fn discard(&mut self) {
        self.wbuf = Vec::new();
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        if self.pid > 0 {
            // SAFETY: plain syscall
            unsafe { libc::kill(self.pid, libc::SIGHUP) };
        }
    }
}

/// Runs in the forked child: undoes the parent's signal routing, makes the
/// slave the controlling terminal and stdio, and execs.
unsafe fn child_exec(
    slave: *const libc::c_char,
    argv: &[*const libc::c_char],
    envp: &[*const libc::c_char],
    use_path: bool,
) -> ! {
    unsafe {
        let mut mask = std::mem::zeroed();
        libc::sigemptyset(&mut mask);
        libc::sigprocmask(libc::SIG_SETMASK, &mask, std::ptr::null_mut());
        for sig in 1..65 {
            // NSIG; SIGKILL/SIGSTOP just fail
            libc::signal(sig, libc::SIG_DFL);
        }

        if libc::setsid() < 0 {
            libc::_exit(127);
        }
        let fd = libc::open(slave, libc::O_RDWR | libc::O_NOCTTY);
        if fd < 0 || libc::ioctl(fd, libc::TIOCSCTTY, 0) < 0 {
            libc::_exit(127);
        }
        if libc::dup2(fd, 0) < 0 || libc::dup2(fd, 1) < 0 || libc::dup2(fd, 2) < 0 {
            libc::_exit(127);
        }
        if fd > 2 {
            libc::close(fd);
        }

        if use_path {
            libc::execvpe(argv[0], argv.as_ptr(), envp.as_ptr());
        } else {
            libc::execve(argv[0], argv.as_ptr(), envp.as_ptr());
        }
        libc::_exit(127)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_is_scrubbed() {
        let env = child_env("xterm-256color");
        let has = |p: &str| env.iter().any(|e| e.as_bytes().starts_with(p.as_bytes()));
        assert!(has("TERM=xterm-256color"));
        assert!(has("COLORTERM=truecolor"));
        assert!(!has("KITTY_") && !has("COLUMNS="));
    }

    #[test]
    fn runs_command_and_reports_eof() {
        let argv = [OsString::from("printf"), OsString::from("hi")];
        let mut pty = Pty::spawn(Some(&argv), "dumb", 80, 24, 0, 0).unwrap();
        let mut out = Vec::new();
        let mut buf = [0u8; 64];
        loop {
            match pty.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => out.extend_from_slice(&buf[..n]),
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(5)),
            }
        }
        assert_eq!(out, b"hi");
        // SAFETY: reap our own child
        unsafe { libc::waitpid(pty.pid, std::ptr::null_mut(), 0) };
        pty.pid = -1;
    }
}
