//! Deterministic fixed-buffer free-list allocator for `no_std` device builds.
//!
//! `daily_record_core::segment_index` allocates short-lived `Vec<u8>` buffers (~156 B)
//! during scan/append. This 8 KiB static pool supports arbitrary alloc/dealloc with
//! block coalescing and zero OS heap dependency.

use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;
use core::ptr::null_mut;
use core::sync::atomic::{AtomicBool, Ordering};

const POOL_SIZE: usize = 8192;
const ALIGN: usize = 8;

#[repr(C, align(8))]
struct BlockHeader {
    size: usize, // total block size including this header
    free: bool,
}

const HDR_SIZE: usize = core::mem::size_of::<BlockHeader>();

#[repr(C, align(8))]
pub struct StaticPool {
    buf: UnsafeCell<[u8; POOL_SIZE]>,
    inited: AtomicBool,
    lock: AtomicBool,
}

unsafe impl Sync for StaticPool {}

impl StaticPool {
    pub const fn new() -> Self {
        Self {
            buf: UnsafeCell::new([0u8; POOL_SIZE]),
            inited: AtomicBool::new(false),
            lock: AtomicBool::new(false),
        }
    }

    fn acquire(&self) {
        while self
            .lock
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
    }

    fn release(&self) {
        self.lock.store(false, Ordering::Release);
    }

    unsafe fn ensure_init(&self) {
        if !self.inited.load(Ordering::Relaxed) {
            let base = (*self.buf.get()).as_mut_ptr() as *mut BlockHeader;
            base.write(BlockHeader {
                size: POOL_SIZE,
                free: true,
            });
            self.inited.store(true, Ordering::Release);
        }
    }

    unsafe fn coalesce(&self) {
        let base = (*self.buf.get()).as_mut_ptr();
        let end = base.add(POOL_SIZE);
        let mut cur = base;
        while cur < end {
            let hdr = &mut *(cur as *mut BlockHeader);
            let next = cur.add(hdr.size);
            if hdr.free && next < end {
                let next_hdr = &*(next as *const BlockHeader);
                if next_hdr.free {
                    hdr.size += next_hdr.size;
                    continue;
                }
            }
            cur = next;
        }
    }
}

unsafe impl GlobalAlloc for StaticPool {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if layout.size() == 0 {
            return ALIGN as *mut u8;
        }
        let align = layout.align().max(ALIGN);
        if align > ALIGN {
            // Keep alignment simple and predictable for small Vec/slice allocations.
            return null_mut();
        }
        let needed = layout.size().next_multiple_of(ALIGN);
        let total = match HDR_SIZE.checked_add(needed) {
            Some(t) => t,
            None => return null_mut(),
        };

        self.acquire();
        self.ensure_init();

        let base = (*self.buf.get()).as_mut_ptr();
        let end = base.add(POOL_SIZE);
        let mut cur = base;
        let mut result = null_mut();

        while cur < end {
            let hdr = &mut *(cur as *mut BlockHeader);
            if hdr.free && hdr.size >= total {
                let rem = hdr.size - total;
                if rem >= HDR_SIZE + ALIGN {
                    hdr.size = total;
                    let split = cur.add(total) as *mut BlockHeader;
                    split.write(BlockHeader {
                        size: rem,
                        free: true,
                    });
                }
                hdr.free = false;
                result = cur.add(HDR_SIZE);
                break;
            }
            cur = cur.add(hdr.size);
        }

        self.release();
        result
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if ptr.is_null() || layout.size() == 0 {
            return;
        }
        self.acquire();
        let base = (*self.buf.get()).as_mut_ptr();
        let end = base.add(POOL_SIZE);
        let hdr_ptr = ptr.sub(HDR_SIZE);
        if hdr_ptr >= base && hdr_ptr < end {
            let hdr = &mut *(hdr_ptr as *mut BlockHeader);
            hdr.free = true;
            self.coalesce();
        }
        self.release();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alloc_dealloc_and_coalesce() {
        let pool = StaticPool::new();
        let l1 = Layout::from_size_align(156, 8).unwrap();
        let l2 = Layout::from_size_align(256, 8).unwrap();
        unsafe {
            let p1 = pool.alloc(l1);
            let p2 = pool.alloc(l2);
            assert!(!p1.is_null());
            assert!(!p2.is_null());
            assert_ne!(p1, p2);
            pool.dealloc(p1, l1);
            pool.dealloc(p2, l2);
            // After coalescing, a large allocation almost filling the pool must succeed.
            let big = Layout::from_size_align(7800, 8).unwrap();
            let p3 = pool.alloc(big);
            assert!(!p3.is_null());
            pool.dealloc(p3, big);
        }
    }
}
