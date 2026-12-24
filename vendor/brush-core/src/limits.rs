//! Limits that keep a script from taking down the process it shares with its host.
//! Running out of stack or memory aborts the whole process.

use std::{cell::Cell, sync::OnceLock};

use crate::error;

/// What scripts may use. Small devices get less.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Limits {
    /// The longest value a variable or command substitution may hold, in bytes.
    pub value: usize,
    /// The most elements an array or brace expansion may have.
    pub elements: usize,
    /// How many shells one script may have alive at a time. Stops a fork bomb, which
    /// here would exhaust the host's threads.
    pub shells: usize,
}

static LIMITS: OnceLock<Limits> = OnceLock::new();

impl Limits {
    const MIB: u64 = 1024 * 1024;
    /// What a live shell takes, nearly all of it stack. Unoptimized code needs more.
    const SHELL: u64 = if cfg!(debug_assertions) { 5 } else { 2 } * Self::MIB;
    const LARGEST: Self = Self {
        value: 128 * 1024 * 1024,
        elements: 4_000_000,
        shells: 2000,
    };

    /// Returns the limits for a device with this much memory, in bytes.
    fn for_memory(memory: u64) -> Self {
        let share = |part: u64, least: usize, most: usize| {
            usize::try_from(memory / part).map_or(most, |share| share.clamp(least, most))
        };
        // The stacks of all threads must fit in the address space.
        let shells = if cfg!(target_pointer_width = "32") {
            100
        } else {
            Self::LARGEST.shells
        };
        Self {
            value: share(16, 1024 * 1024, Self::LARGEST.value),
            elements: share(512, 50_000, Self::LARGEST.elements),
            // Together they may take a quarter of the memory.
            shells: share(4 * Self::SHELL, 32, shells),
        }
    }

    pub(crate) fn get() -> Self {
        LIMITS.get().copied().unwrap_or(Self::LARGEST)
    }
}

/// Fits the limits to the device's memory, in bytes. Only the first call counts.
pub fn set_device_memory(bytes: u64) {
    let _ = LIMITS.set(Limits::for_memory(bytes));
}

/// How deeply brackets and compound commands may nest in a script's text.
const MAX_NESTING: usize = 200;

/// Stack kept free for whatever a command does before the next check.
const RESERVED_STACK: usize = 2 * 1024 * 1024;

thread_local! {
    static STACK: Cell<Option<(usize, usize)>> = const { Cell::new(None) };
}

/// Notes the size of the current thread's stack. Call it where the thread starts;
/// recursion is only limited on threads that did.
pub fn note_stack_size(bytes: usize) {
    STACK.set(Some((stack_pointer(), bytes)));
}

#[inline(never)]
fn stack_pointer() -> usize {
    let here = 0u8;
    std::hint::black_box(&raw const here) as usize
}

pub(crate) fn check_stack() -> Result<(), error::Error> {
    match STACK.get() {
        Some((start, size))
            if start.saturating_sub(stack_pointer()) > size.saturating_sub(RESERVED_STACK) =>
        {
            Err(error::Error::from(error::ErrorKind::MaxFunctionCallDepthExceeded).into_fatal())
        }
        _ => Ok(()),
    }
}

pub(crate) fn check_value(bytes: usize) -> Result<(), error::Error> {
    if bytes > Limits::get().value {
        return Err(error::Error::from(error::ErrorKind::ValueTooLarge).into_fatal());
    }
    Ok(())
}

pub(crate) fn check_elements(count: usize) -> Result<(), error::Error> {
    if count > Limits::get().elements {
        return Err(error::Error::from(error::ErrorKind::ValueTooLarge).into_fatal());
    }
    Ok(())
}

/// Returns whether the text nests too deeply for the recursive parser. An
/// estimate: quotes, comments and here-documents may hide or add brackets.
pub(crate) fn nests_too_deeply(text: &str) -> bool {
    let mut depth = 0usize;
    let mut quote = None;
    let mut word = 0;
    let bytes = text.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        let byte = bytes[at];
        match (quote, byte) {
            (Some(b'\''), _) => {
                if byte == b'\'' {
                    quote = None;
                }
            }
            (_, b'\\') => at += 1,
            (None, b'\'') => quote = Some(b'\''),
            (None, b'"') => quote = Some(b'"'),
            (Some(_), b'"') => quote = None,
            (_, b'(' | b'{') => depth += 1,
            (_, b')' | b'}') => depth = depth.saturating_sub(1),
            _ => {}
        }
        if quote.is_none() && !byte.is_ascii_alphanumeric() {
            match text.get(word..at) {
                Some("if" | "while" | "until" | "for" | "case" | "select") => depth += 1,
                Some("fi" | "done" | "esac") => depth = depth.saturating_sub(1),
                _ => {}
            }
            word = at + 1;
        }
        if depth > MAX_NESTING {
            return true;
        }
        at += 1;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::{Limits, nests_too_deeply};

    #[test]
    fn small_devices_get_smaller_limits() {
        let router = Limits::for_memory(128 * Limits::MIB);
        assert_eq!(router.value, 8 * 1024 * 1024);
        assert_eq!((router.elements, router.shells), (262_144, 32));
        #[cfg(target_pointer_width = "64")]
        assert_eq!(Limits::for_memory(65_536 * Limits::MIB), Limits::LARGEST);
        assert!(Limits::for_memory(0).value > 0);
    }

    #[test]
    fn only_deep_nesting_is_refused() {
        assert!(nests_too_deeply(&"(".repeat(300)));
        assert!(nests_too_deeply(&"$(echo ".repeat(300)));
        assert!(nests_too_deeply(&"if true; then ".repeat(300)));
        assert!(!nests_too_deeply(&"(a) ".repeat(300)));
        assert!(!nests_too_deeply(&"for i in 1; do :; done\n".repeat(300)));
        assert!(!nests_too_deeply(&format!("echo '{}'", "(".repeat(300))));
    }
}
