//! `epoll` registry, `signalfd` signals and `timerfd` timers. Port of
//! `loop.c` (itself adapted from foot's `fdm.c`), reduced to what a token
//! dispatch needs: `wait()` hands back `(token, events)` pairs and the caller
//! matches on the token, so there are no callbacks and no deferred frees.
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};

pub use libc::{EPOLLHUP, EPOLLIN, EPOLLOUT};

fn cvt(r: libc::c_int) -> io::Result<libc::c_int> {
    if r < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(r)
    }
}

pub struct EventLoop {
    epfd: OwnedFd,
    events: Vec<libc::epoll_event>,
}

impl EventLoop {
    pub fn new() -> io::Result<Self> {
        // SAFETY: plain syscall; the returned fd is owned from here on
        let fd = cvt(unsafe { libc::epoll_create1(libc::EPOLL_CLOEXEC) })?;
        let epfd = unsafe { OwnedFd::from_raw_fd(fd) };
        Ok(EventLoop {
            epfd,
            events: vec![libc::epoll_event { events: 0, u64: 0 }; 32],
        })
    }

    fn ctl(&self, op: libc::c_int, fd: RawFd, events: i32, token: u64) -> io::Result<()> {
        let mut ev = libc::epoll_event {
            events: events as u32,
            u64: token,
        };
        // SAFETY: ev outlives the call
        cvt(unsafe { libc::epoll_ctl(self.epfd.as_raw_fd(), op, fd, &mut ev) }).map(drop)
    }

    pub fn add(&self, fd: RawFd, events: i32, token: u64) -> io::Result<()> {
        self.ctl(libc::EPOLL_CTL_ADD, fd, events, token)
    }

    /// Replaces the interest set of a registered fd.
    pub fn modify(&self, fd: RawFd, events: i32, token: u64) -> io::Result<()> {
        self.ctl(libc::EPOLL_CTL_MOD, fd, events, token)
    }

    /// Unregisters `fd` without closing it.
    pub fn del(&self, fd: RawFd) {
        let _ = self.ctl(libc::EPOLL_CTL_DEL, fd, 0, 0);
    }

    /// Blocks until something is ready; `EINTR` yields an empty batch.
    pub fn wait(&mut self) -> io::Result<impl Iterator<Item = (u64, i32)> + '_> {
        // SAFETY: the buffer holds `len` initialized events
        let n = unsafe {
            libc::epoll_wait(
                self.epfd.as_raw_fd(),
                self.events.as_mut_ptr(),
                self.events.len() as i32,
                -1,
            )
        };
        let n = match cvt(n) {
            Ok(n) => n as usize,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => 0,
            Err(e) => return Err(e),
        };
        Ok(self.events[..n]
            .iter()
            .map(|e| ({ e.u64 }, { e.events } as i32)))
    }
}

fn sigset(signals: &[i32]) -> libc::sigset_t {
    // SAFETY: sigemptyset initializes the set
    unsafe {
        let mut set = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        for &s in signals {
            libc::sigaddset(&mut set, s);
        }
        set
    }
}

/// Blocks `signals` and delivers them through a `signalfd`; the previous
/// mask comes back on drop.
pub struct Signals {
    fd: OwnedFd,
    old_mask: libc::sigset_t,
}

impl Signals {
    pub fn new(signals: &[i32]) -> io::Result<Self> {
        let set = sigset(signals);
        // SAFETY: sets are initialized; the fd is owned from here on
        unsafe {
            let mut old_mask = std::mem::zeroed();
            cvt(libc::sigprocmask(libc::SIG_BLOCK, &set, &mut old_mask))?;
            match cvt(libc::signalfd(
                -1,
                &set,
                libc::SFD_NONBLOCK | libc::SFD_CLOEXEC,
            )) {
                Ok(fd) => Ok(Signals {
                    fd: OwnedFd::from_raw_fd(fd),
                    old_mask,
                }),
                Err(e) => {
                    libc::sigprocmask(libc::SIG_SETMASK, &old_mask, std::ptr::null_mut());
                    Err(e)
                }
            }
        }
    }

    pub fn fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }

    /// The next pending signal, or `None` once drained.
    pub fn next(&self) -> Option<i32> {
        // SAFETY: reads at most size_of::<signalfd_siginfo>() into info
        unsafe {
            let mut info: libc::signalfd_siginfo = std::mem::zeroed();
            let size = size_of::<libc::signalfd_siginfo>();
            loop {
                let n = libc::read(self.fd(), (&raw mut info).cast(), size);
                if n == size as isize {
                    return Some(info.ssi_signo as i32);
                }
                if n < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return None;
            }
        }
    }
}

impl Drop for Signals {
    fn drop(&mut self) {
        // SAFETY: restores the mask saved in new()
        unsafe { libc::sigprocmask(libc::SIG_SETMASK, &self.old_mask, std::ptr::null_mut()) };
    }
}

/// A non-blocking `CLOCK_MONOTONIC` timerfd; register `fd()` with the loop
/// and `ack()` on every wakeup.
pub struct Timer(OwnedFd);

impl Timer {
    pub fn new() -> io::Result<Self> {
        // SAFETY: plain syscall; the returned fd is owned from here on
        let fd = cvt(unsafe {
            libc::timerfd_create(
                libc::CLOCK_MONOTONIC,
                libc::TFD_NONBLOCK | libc::TFD_CLOEXEC,
            )
        })?;
        Ok(Timer(unsafe { OwnedFd::from_raw_fd(fd) }))
    }

    pub fn fd(&self) -> RawFd {
        self.0.as_raw_fd()
    }

    /// Arms the timer; `first_ns == 0` disarms it.
    pub fn set(&self, first_ns: u64, interval_ns: u64) {
        let ts = |ns: u64| libc::timespec {
            tv_sec: (ns / 1_000_000_000) as _,
            tv_nsec: (ns % 1_000_000_000) as _,
        };
        let spec = libc::itimerspec {
            it_value: ts(first_ns),
            it_interval: ts(interval_ns),
        };
        // SAFETY: spec outlives the call
        if unsafe { libc::timerfd_settime(self.fd(), 0, &spec, std::ptr::null_mut()) } < 0 {
            astralia::log_err!(
                "loop",
                "failed to arm timerfd: {}",
                io::Error::last_os_error()
            );
        }
    }

    /// Drains the expiration count.
    pub fn ack(&self) -> u64 {
        let mut n = 0u64;
        // SAFETY: reads 8 bytes into n
        unsafe { libc::read(self.fd(), (&raw mut n).cast(), 8) };
        n
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timer_fires_through_loop() {
        let mut ev = EventLoop::new().unwrap();
        let t = Timer::new().unwrap();
        ev.add(t.fd(), EPOLLIN, 7).unwrap();
        t.set(1_000_000, 0);
        let got: Vec<_> = ev.wait().unwrap().collect();
        assert_eq!(got, [(7, EPOLLIN)]);
        assert_eq!(t.ack(), 1);
        ev.del(t.fd());
    }
}
