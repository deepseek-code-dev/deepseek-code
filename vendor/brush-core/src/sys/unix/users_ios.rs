//! User and group information on iOS. The `uzers` crate doesn't build there, and an app sees no
//! user but its own.
#![allow(clippy::unnecessary_wraps, reason = "the signatures are those of `users.rs`")]

use crate::error;
use nix::unistd;
use std::path::PathBuf;

/// The user that every app runs as.
const NAME: &str = "mobile";

pub(crate) fn is_root() -> bool {
    unistd::getuid().is_root()
}

pub(crate) fn get_user_home_dir(username: &str) -> Option<PathBuf> {
    (username == NAME).then(get_current_user_home_dir).flatten()
}

/// The app's own container.
pub(crate) fn get_current_user_home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

pub(crate) fn get_current_user_default_shell() -> Option<PathBuf> {
    None
}

pub(crate) fn get_current_uid() -> Result<u32, error::Error> {
    Ok(unistd::getuid().as_raw())
}

pub(crate) fn get_current_gid() -> Result<u32, error::Error> {
    Ok(unistd::getgid().as_raw())
}

pub(crate) fn get_effective_uid() -> Result<u32, error::Error> {
    Ok(unistd::geteuid().as_raw())
}

pub(crate) fn get_effective_gid() -> Result<u32, error::Error> {
    Ok(unistd::getegid().as_raw())
}

pub(crate) fn get_current_username() -> Result<String, error::Error> {
    Ok(NAME.to_owned())
}

pub(crate) fn get_user_group_ids() -> Result<Vec<u32>, error::Error> {
    Ok(vec![unistd::getgid().as_raw()])
}

pub(crate) fn get_all_users() -> Result<Vec<String>, error::Error> {
    Ok(vec![NAME.to_owned()])
}

pub(crate) fn get_all_groups() -> Result<Vec<String>, error::Error> {
    Ok(vec![NAME.to_owned()])
}
