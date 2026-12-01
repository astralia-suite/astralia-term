use std::sync::atomic::{AtomicU8, Ordering};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Err,
    Warn,
    Info,
    Dbg,
}

static MAX_LEVEL: AtomicU8 = AtomicU8::new(Level::Info as u8);

pub fn set_level(lvl: Level) {
    MAX_LEVEL.store(lvl as u8, Ordering::Relaxed);
}

pub fn enabled(lvl: Level) -> bool {
    lvl as u8 <= MAX_LEVEL.load(Ordering::Relaxed)
}

pub fn write(lvl: Level, module: &str, args: std::fmt::Arguments) {
    let prefix = ["err", "warn", "info", "dbg"][lvl as usize];
    eprintln!("{prefix}: {module}: {args}");
}

#[macro_export]
macro_rules! log_at {
    ($lvl:expr, $module:expr, $($arg:tt)*) => {
        if $crate::core::log::enabled($lvl) {
            $crate::core::log::write($lvl, $module, format_args!($($arg)*));
        }
    };
}
#[macro_export]
macro_rules! log_err { ($m:expr, $($a:tt)*) => { $crate::log_at!($crate::core::log::Level::Err, $m, $($a)*) }; }
#[macro_export]
macro_rules! log_warn { ($m:expr, $($a:tt)*) => { $crate::log_at!($crate::core::log::Level::Warn, $m, $($a)*) }; }
#[macro_export]
macro_rules! log_info { ($m:expr, $($a:tt)*) => { $crate::log_at!($crate::core::log::Level::Info, $m, $($a)*) }; }
#[macro_export]
macro_rules! log_dbg { ($m:expr, $($a:tt)*) => { $crate::log_at!($crate::core::log::Level::Dbg, $m, $($a)*) }; }
