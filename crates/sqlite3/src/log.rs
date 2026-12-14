//! The error log: `sqlite3_log()` and the `SQLITE_CONFIG_LOG` hook.
//!
//! SQLite reports conditions that are worth knowing about but are not
//! errors of any one call (a file renamed while open, a failed `close()`)
//! by passing a result code and a message to an application-supplied
//! callback.  With no callback installed, messages are dropped.

use std::sync::{Arc, RwLock};

use crate::error::ErrorCode;

/// The callback installed with `sqlite3_config(SQLITE_CONFIG_LOG, ...)`.
pub type LogHook = Arc<dyn Fn(ErrorCode, &[u8]) + Send + Sync>;

static HOOK: RwLock<Option<LogHook>> = RwLock::new(None);

/// Install (or with `None`, remove) the log callback.
pub fn set_log_hook(hook: Option<LogHook>) {
    *HOOK
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = hook;
}

/// Is a log callback installed?  (`sqlite3GlobalConfig.xLog!=0`.)
pub fn is_enabled() -> bool {
    HOOK.read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .is_some()
}

/// `sqlite3_log`: pass `code` and `msg` to the callback, if any.
///
/// C renders the message into a 700-byte buffer first
/// ([`crate::printf::log_message`]); callers that format with SQLite's
/// printf should use that so long messages are cut off the same way.
pub fn log(code: ErrorCode, msg: &[u8]) {
    let hook = HOOK
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    if let Some(h) = hook {
        h(code, msg);
    }
}

/// `sqlite3_log` with SQLite's printf: format (into C's 700-byte buffer)
/// only when a callback is installed.
pub fn logf(code: ErrorCode, fmt: &[u8], args: &[crate::printf::Arg<'_>]) {
    if is_enabled() {
        log(code, &crate::printf::log_message(fmt, args));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    type Seen = Arc<Mutex<Vec<(i32, Vec<u8>)>>>;

    #[test]
    fn hook_receives_messages() {
        let seen: Seen = Arc::default();
        let s2 = Arc::clone(&seen);
        set_log_hook(Some(Arc::new(move |c, m| {
            s2.lock().unwrap().push((c.0, m.to_vec()));
        })));
        assert!(is_enabled());
        log(ErrorCode::WARNING, b"hello");
        set_log_hook(None);
        log(ErrorCode::WARNING, b"dropped");
        let v = seen.lock().unwrap();
        assert!(v.contains(&(ErrorCode::WARNING.0, b"hello".to_vec())));
        assert!(!v.iter().any(|(_, m)| m == b"dropped"));
    }
}
