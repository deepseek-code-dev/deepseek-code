//! Libraries that are loaded on first use.
use std::ffi::{c_void, CStr, CString};
use std::path::Path;

use anyhow::{anyhow, Result};

/// A library that stays loaded: both start threads that outlive a call.
pub struct Library(*mut c_void);

unsafe impl Send for Library {}
unsafe impl Sync for Library {}

impl Library {
    pub fn open(path: &Path) -> Result<Self> {
        let name = CString::new(path.as_os_str().as_encoded_bytes())?;
        // GLOBAL: Python's extension modules look the interpreter's symbols up.
        let handle = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_GLOBAL) };
        if handle.is_null() {
            return Err(anyhow!("cannot load {}: {}", path.display(), Self::error()));
        }
        Ok(Self(handle))
    }

    /// # Safety
    /// `T` has to be a function pointer with the type of the symbol.
    pub unsafe fn get<T: Copy>(&self, name: &CStr) -> Result<T> {
        assert_eq!(size_of::<T>(), size_of::<*mut c_void>());
        let symbol = libc::dlsym(self.0, name.as_ptr());
        if symbol.is_null() {
            return Err(anyhow!("{}", Self::error()));
        }
        Ok(std::mem::transmute_copy(&symbol))
    }

    fn error() -> String {
        let text = unsafe { libc::dlerror() };
        if text.is_null() {
            return "unknown error".into();
        }
        unsafe { CStr::from_ptr(text) }.to_string_lossy().into_owned()
    }
}

/// Declares a struct of the C functions that a library has to have.
#[macro_export]
macro_rules! symbols {
    ($type:ident { $($name:ident: fn($($arg:ty),*) $(-> $ret:ty)?;)* }) => {
        #[allow(non_snake_case)]
        struct $type { $($name: unsafe extern "C" fn($($arg),*) $(-> $ret)?,)* }
        impl $type {
            fn load(library: &$crate::Library) -> anyhow::Result<Self> {
                Ok(Self { $($name: unsafe {
                    library.get(&std::ffi::CString::new(stringify!($name))?)?
                },)* })
            }
        }
    };
}
