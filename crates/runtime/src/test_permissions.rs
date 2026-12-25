//! Lets a test that removes write permission work when it runs as root.

/// Until dropped, this thread and the threads it starts obey permission bits.
pub(crate) struct ObeyPermissionBits {
    #[cfg(target_os = "linux")]
    previous: Option<[CapabilityData; 2]>,
    /// Capabilities belong to a thread.
    _thread: std::marker::PhantomData<*const ()>,
}

#[cfg(target_os = "linux")]
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CapabilityData {
    effective: u32,
    permitted: u32,
    inheritable: u32,
}

#[cfg(target_os = "linux")]
fn capabilities(call: libc::c_long, data: &mut [CapabilityData; 2]) {
    #[repr(C)]
    struct Header {
        version: u32,
        pid: libc::c_int,
    }
    // _LINUX_CAPABILITY_VERSION_3 and the calling thread.
    let mut header = Header { version: 0x2008_0522, pid: 0 };
    // SAFETY: version 3 reads or writes exactly two data entries, and both
    // pointers are valid for the call.
    let result = unsafe { libc::syscall(call, &mut header, data.as_mut_ptr()) };
    assert_eq!(result, 0, "{}", std::io::Error::last_os_error());
}

pub(crate) fn obey_permission_bits() -> ObeyPermissionBits {
    #[cfg(target_os = "linux")]
    let previous = (unsafe { libc::geteuid() } == 0).then(|| {
        let mut data = [CapabilityData::default(); 2];
        capabilities(libc::SYS_capget, &mut data);
        let previous = data;
        // CAP_DAC_OVERRIDE and CAP_DAC_READ_SEARCH.
        data[0].effective &= !(1 << 1 | 1 << 2);
        capabilities(libc::SYS_capset, &mut data);
        previous
    });
    ObeyPermissionBits {
        #[cfg(target_os = "linux")]
        previous,
        _thread: std::marker::PhantomData,
    }
}

#[cfg(target_os = "linux")]
impl Drop for ObeyPermissionBits {
    fn drop(&mut self) {
        if let Some(mut previous) = self.previous {
            capabilities(libc::SYS_capset, &mut previous);
        }
    }
}
