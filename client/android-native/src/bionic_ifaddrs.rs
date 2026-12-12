//! bionic compatibility for `getifaddrs` / `freeifaddrs` on API 23.
//!
//! WHY THIS EXISTS
//!
//! `if-addrs` (used by `p2pnet-netbind` and `p2pnet-nat`) resolves interface
//! addresses through the C library's `getifaddrs`. bionic only exports that
//! function from API 24 (`ifaddrs.h: __INTRODUCED_IN(24)`), so a shared object
//! that references it cannot even be loaded on API 23: the dynamic linker
//! reports `cannot locate symbol "getifaddrs"` and `System.loadLibrary` throws.
//!
//! Defining the two symbols here makes that reference resolve inside this
//! library instead of the C library:
//!
//! * API >= 24: forward to bionic through a `dlopen("libc.so")` + `dlsym`
//!   lookup, so the behaviour is exactly what it was before this module existed.
//! * API 23: answer from `SIOCGIFCONF` / `SIOCGIFFLAGS` / `SIOCGIFNETMASK`,
//!   which every Android release supports. Only IPv4 addresses are reported;
//!   IPv6 local addresses are unavailable on API 23.
//!
//! `getifaddrs` and `freeifaddrs` both decide the same way, so a list produced
//! by one implementation is always released by the matching one.

use std::ffi::{c_char, c_int, c_uint, c_void, CStr, CString};
use std::mem;
use std::ptr;

type GetIfAddrsFn = unsafe extern "C" fn(*mut *mut libc::ifaddrs) -> c_int;
type FreeIfAddrsFn = unsafe extern "C" fn(*mut libc::ifaddrs);

/// Interfaces reported per `SIOCGIFCONF` pass; doubled (up to 512) when the
/// kernel reports a truncated list.
const IFREQ_SLOTS: usize = 64;

/// # Safety
///
/// `list` must be a valid pointer to a `*mut ifaddrs` slot, as required by
/// `getifaddrs`. The returned list must be released with [`freeifaddrs`].
#[no_mangle]
pub unsafe extern "C" fn getifaddrs(list: *mut *mut libc::ifaddrs) -> c_int {
    if let Some(forward) = bionic::get_if_addrs() {
        return forward(list);
    }
    collect_ipv4(list)
}

/// # Safety
///
/// `list` must be null or a list previously returned by [`getifaddrs`].
#[no_mangle]
pub unsafe extern "C" fn freeifaddrs(list: *mut libc::ifaddrs) {
    if let Some(forward) = bionic::free_if_addrs() {
        forward(list);
        return;
    }
    release_ipv4(list);
}

mod bionic {
    use super::*;
    use std::sync::OnceLock;

    /// Handles and raw pointers are cached as `usize` so they can live in a
    /// `OnceLock`; the libraries involved are never unloaded.
    fn libc_handle() -> *mut c_void {
        static HANDLE: OnceLock<usize> = OnceLock::new();
        *HANDLE
            .get_or_init(|| unsafe { libc::dlopen(c"libc.so".as_ptr(), libc::RTLD_NOW) as usize })
            as *mut c_void
    }

    fn symbol(name: &CStr) -> usize {
        unsafe { libc::dlsym(libc_handle(), name.as_ptr()) as usize }
    }

    pub(super) fn get_if_addrs() -> Option<GetIfAddrsFn> {
        static ADDRESS: OnceLock<usize> = OnceLock::new();
        match *ADDRESS.get_or_init(|| symbol(c"getifaddrs")) {
            0 => None,
            address => Some(unsafe { mem::transmute::<usize, GetIfAddrsFn>(address) }),
        }
    }

    pub(super) fn free_if_addrs() -> Option<FreeIfAddrsFn> {
        static ADDRESS: OnceLock<usize> = OnceLock::new();
        match *ADDRESS.get_or_init(|| symbol(c"freeifaddrs")) {
            0 => None,
            address => Some(unsafe { mem::transmute::<usize, FreeIfAddrsFn>(address) }),
        }
    }
}

unsafe fn collect_ipv4(list: *mut *mut libc::ifaddrs) -> c_int {
    if list.is_null() {
        return -1;
    }
    *list = ptr::null_mut();

    let sock = libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0);
    if sock < 0 {
        return -1;
    }
    let result = collect_with_socket(sock, list);
    libc::close(sock);
    result
}

unsafe fn collect_with_socket(sock: c_int, list: *mut *mut libc::ifaddrs) -> c_int {
    let mut slots = IFREQ_SLOTS;
    loop {
        let mut requests: Vec<libc::ifreq> = (0..slots).map(|_| mem::zeroed()).collect();
        let capacity = slots * mem::size_of::<libc::ifreq>();
        let mut conf = libc::ifconf {
            ifc_len: capacity as c_int,
            ifc_ifcu: libc::__c_anonymous_ifc_ifcu {
                ifcu_buf: requests.as_mut_ptr() as *mut c_char,
            },
        };
        if libc::ioctl(sock, libc::SIOCGIFCONF as libc::c_int, &mut conf) < 0 {
            return -1;
        }

        let used = conf.ifc_len as usize;
        if used >= capacity && slots < 512 {
            // The kernel filled the buffer exactly: the list may be truncated,
            // so retry once with a larger buffer instead of dropping entries.
            slots *= 2;
            continue;
        }

        let count = (used / mem::size_of::<libc::ifreq>()).min(slots);
        let mut head: *mut libc::ifaddrs = ptr::null_mut();
        let mut tail: *mut libc::ifaddrs = ptr::null_mut();
        for request in requests.iter().take(count) {
            let name = CStr::from_ptr(request.ifr_name.as_ptr()).to_string_lossy();
            let address = request.ifr_ifru.ifru_addr;
            if address.sa_family as c_int != libc::AF_INET {
                continue;
            }
            let node = build_node(sock, &name, address);
            if node.is_null() {
                continue;
            }
            if head.is_null() {
                head = node;
            } else {
                (*tail).ifa_next = node;
            }
            tail = node;
        }
        *list = head;
        return 0;
    }
}

/// Builds one list node, or null when the interface name cannot be encoded.
unsafe fn build_node(sock: c_int, name: &str, address: libc::sockaddr) -> *mut libc::ifaddrs {
    let encoded = match CString::new(name) {
        Ok(value) => value,
        Err(_) => return ptr::null_mut(),
    };

    let mut flags_request: libc::ifreq = mem::zeroed();
    write_name(&mut flags_request, &encoded);
    let flags = if libc::ioctl(sock, libc::SIOCGIFFLAGS as libc::c_int, &mut flags_request) < 0 {
        0
    } else {
        flags_request.ifr_ifru.ifru_flags as c_uint
    };

    let mut netmask_request: libc::ifreq = mem::zeroed();
    write_name(&mut netmask_request, &encoded);
    let netmask = if libc::ioctl(
        sock,
        libc::SIOCGIFNETMASK as libc::c_int,
        &mut netmask_request,
    ) < 0
    {
        ptr::null_mut()
    } else {
        let value = netmask_request.ifr_ifru.ifru_netmask;
        Box::into_raw(Box::new(value)) as *mut libc::sockaddr
    };

    Box::into_raw(Box::new(libc::ifaddrs {
        ifa_next: ptr::null_mut(),
        ifa_name: encoded.into_raw(),
        ifa_flags: flags,
        ifa_addr: Box::into_raw(Box::new(address)) as *mut libc::sockaddr,
        ifa_netmask: netmask,
        ifa_ifu: ptr::null_mut(),
        ifa_data: ptr::null_mut(),
    }))
}

unsafe fn write_name(request: &mut libc::ifreq, name: &CStr) {
    let bytes = name.to_bytes();
    let limit = bytes.len().min(libc::IFNAMSIZ - 1);
    for (slot, byte) in request.ifr_name.iter_mut().zip(bytes.iter().take(limit)) {
        *slot = *byte as c_char;
    }
}

unsafe fn release_ipv4(mut current: *mut libc::ifaddrs) {
    while !current.is_null() {
        let next = (*current).ifa_next;
        if !(*current).ifa_name.is_null() {
            drop(CString::from_raw((*current).ifa_name));
        }
        if !(*current).ifa_addr.is_null() {
            drop(Box::from_raw((*current).ifa_addr as *mut libc::sockaddr));
        }
        if !(*current).ifa_netmask.is_null() {
            drop(Box::from_raw((*current).ifa_netmask as *mut libc::sockaddr));
        }
        drop(Box::from_raw(current));
        current = next;
    }
}
