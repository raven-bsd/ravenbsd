// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;
use core::sync::atomic::Ordering;

#[test]
fn the_last_thread_calls_the_process_exit_hook() {
    let _serial = crate::test_support::serial();
    let kernel = crate::test_support::MockKernel::new();
    crate::libc_state::LIBC.reset(kernel.tcb());
    crate::thread::list::reset_for_fork_child();
    let pthread = crate::thread::current_pthread_mut(&kernel);
    let address = pthread as *mut raven_libc_tls::Pthread as usize;
    raw::set_links(pthread, address, address);
    raw::install_exit_hook(|code| std::panic::panic_any(code));
    let result = std::panic::catch_unwind(|| exit(&kernel, 7));
    assert!(result.is_err());
    raw::install_exit_hook(|_| -> ! {
        loop {
            std::thread::yield_now();
        }
    });
}

#[test]
fn a_joinable_exit_stores_the_result_and_clears_the_tid() {
    let _serial = crate::test_support::serial();
    let kernel = crate::test_support::MockKernel::new();
    let other = crate::test_support::MockKernel::new();
    crate::libc_state::LIBC.reset(kernel.tcb());
    crate::libc_state::LIBC.add_thread();
    crate::thread::list::reset_for_fork_child();
    let self_pthread = crate::thread::current_pthread_mut(&kernel);
    let self_address = self_pthread as *mut raven_libc_tls::Pthread as usize;
    let peer = crate::thread::current_pthread_mut(&other);
    let peer_address = peer as *mut raven_libc_tls::Pthread as usize;
    raw::set_links(peer, self_address, self_address);
    raw::set_links(self_pthread, peer_address, peer_address);
    raw::install_exit_hook(|code| std::panic::panic_any(code));
    let result = std::panic::catch_unwind(|| exit(&kernel, 0x55));
    assert!(result.is_err());
    assert_eq!(self_pthread.result, 0x55);
    assert_eq!(self_pthread.tid.load(Ordering::Acquire), 0);
    assert_eq!(self_pthread.exit_word.load(Ordering::Acquire), 1);
    assert_eq!(crate::libc_state::LIBC.threads(), 1);
    raw::install_exit_hook(|_| -> ! {
        loop {
            std::thread::yield_now();
        }
    });
}

#[test]
fn a_dynamic_tls_block_outside_the_thread_mapping_is_released() {
    let _serial = crate::test_support::serial();
    let kernel = crate::test_support::MockKernel::new();
    let pthread = crate::thread::current_pthread_mut(&kernel);
    let mapping = vec![0usize; 32 * 1024];
    let base = mapping.as_ptr() as usize;
    let block = (base + PAGE).wrapping_add(TLS_HEADER_BYTES);
    let mapped_base = block & !(PAGE - 1);
    let total = PAGE;
    raw::write_usize(block - TLS_HEADER_BYTES, TLS_MAGIC);
    raw::write_usize(block - TLS_HEADER_BYTES + 8, mapped_base);
    raw::write_usize(block - TLS_HEADER_BYTES + 16, total);
    let mut dtv = vec![0usize; 65];
    raw::write_usize(dtv.as_mut_ptr() as usize, 64);
    raw::write_usize(dtv.as_mut_ptr() as usize + 8, block);
    pthread.dtv.store(
        dtv.as_mut_ptr() as *mut raven_libc_tls::Dtv,
        Ordering::Release,
    );
    pthread.map_base = dtv.as_ptr() as usize;
    pthread.map_size = 8;
    release_dynamic_tls(&kernel, pthread);
    assert_eq!(kernel.unmap_calls(), 1);
    assert_eq!(pthread.map_base, dtv.as_ptr() as usize);
    assert!(pthread.dtv.load(Ordering::Acquire).is_null());
}

#[test]
fn a_static_tls_entry_inside_the_thread_mapping_is_not_released() {
    let _serial = crate::test_support::serial();
    let kernel = crate::test_support::MockKernel::new();
    let pthread = crate::thread::current_pthread_mut(&kernel);
    let mut dtv = vec![0usize; 65];
    raw::write_usize(dtv.as_mut_ptr() as usize, 64);
    raw::write_usize(dtv.as_mut_ptr() as usize + 8, dtv.as_ptr() as usize);
    pthread.dtv.store(
        dtv.as_mut_ptr() as *mut raven_libc_tls::Dtv,
        Ordering::Release,
    );
    pthread.map_base = dtv.as_ptr() as usize;
    pthread.map_size = 8;
    release_dynamic_tls(&kernel, pthread);
    assert_eq!(kernel.unmap_calls(), 0);
}

#[test]
fn thrd_exit_uses_the_same_tail() {
    let _serial = crate::test_support::serial();
    let kernel = crate::test_support::MockKernel::new();
    crate::libc_state::LIBC.reset(kernel.tcb());
    crate::thread::list::reset_for_fork_child();
    let pthread = crate::thread::current_pthread_mut(&kernel);
    let address = pthread as *mut raven_libc_tls::Pthread as usize;
    raw::set_links(pthread, address, address);
    raw::install_exit_hook(|code| std::panic::panic_any(code));
    let result = std::panic::catch_unwind(|| thrd_exit(&kernel, 3));
    assert!(result.is_err());
    raw::install_exit_hook(|_| -> ! {
        loop {
            std::thread::yield_now();
        }
    });
}

#[test]
fn detached_exit_does_not_lose_the_stack_record() {
    let _serial = crate::test_support::serial();
    crate::thread::stack::reset();
    let kernel = crate::test_support::MockKernel::with_caps(
        crate::kernel::KernelCaps::full().with(crate::kernel::CapFlag::ExitEx, false),
    );
    crate::libc_state::LIBC.reset(kernel.tcb());
    crate::libc_state::LIBC.add_thread();
    crate::thread::list::reset_for_fork_child();
    let self_pthread = crate::thread::current_pthread_mut(&kernel);
    let self_address = self_pthread as *mut raven_libc_tls::Pthread as usize;
    let peer_kernel = crate::test_support::MockKernel::new();
    let peer = crate::thread::current_pthread_mut(&peer_kernel);
    let peer_address = peer as *mut raven_libc_tls::Pthread as usize;
    raw::set_links(peer, self_address, self_address);
    raw::set_links(self_pthread, peer_address, peer_address);

    // Occupy every slot of the old fixed queue with live records: their threads have
    // not set `exit_word`, so a reaper cannot reclaim them yet.
    let mut live_owners = std::vec::Vec::new();
    for index in 0..crate::limits::ZOMBIE_MAX {
        let owner_kernel = crate::test_support::MockKernel::new();
        let owner = owner_kernel.tcb();
        raw::tcb(owner).exit_word.store(0, Ordering::Release);
        let _ = crate::thread::stack::push_zombie(
            0x6000_0000 + index * 0x200000,
            crate::limits::DEFAULT_STACK_SIZE + 4096,
            owner,
        );
        live_owners.push(owner);
    }
    assert_eq!(crate::thread::stack::zombies(), crate::limits::ZOMBIE_MAX);

    self_pthread
        .detach_state
        .store(raven_libc_tls::tcb::DT_DETACHED, Ordering::Release);
    self_pthread.map_base = 0x5000_0000;
    self_pthread.map_size = crate::limits::DEFAULT_STACK_SIZE + 4096;
    raw::install_exit_hook(|code| std::panic::panic_any(code));
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| exit(&kernel, 0)));
    assert!(result.is_err());

    // The exiting thread's mapping must keep exactly one record even with the old
    // queue at capacity; the record cannot be silently dropped.
    assert_eq!(
        crate::thread::stack::zombies(),
        crate::limits::ZOMBIE_MAX + 1
    );

    // Every record becomes reclaimable once its owner is confirmed dead, and the
    // burst returns the backing to the fixed cache baseline with one unmap.
    for owner in live_owners {
        raw::tcb(owner).exit_word.store(1, Ordering::Release);
    }
    crate::thread::stack::reap(&kernel);
    assert_eq!(crate::thread::stack::zombies(), 0);
    assert_eq!(
        crate::thread::stack::cached(),
        crate::limits::STACK_CACHE_MAX
    );
    assert_eq!(
        kernel.unmap_calls(),
        crate::limits::ZOMBIE_MAX + 1 - crate::limits::STACK_CACHE_MAX
    );
    crate::thread::stack::reset();
    raw::install_exit_hook(|_| -> ! {
        loop {
            std::thread::yield_now();
        }
    });
}

#[test]
fn a_robust_mutex_is_marked_owner_died_on_exit_without_pg5() {
    let _serial = crate::test_support::serial();
    let kernel = crate::test_support::MockKernel::with_caps(
        crate::kernel::KernelCaps::full().with(crate::kernel::CapFlag::Robust, false),
    );
    crate::libc_state::LIBC.reset(kernel.tcb());
    crate::libc_state::LIBC.add_thread();
    crate::thread::list::reset_for_fork_child();
    let peer = crate::test_support::MockKernel::new();
    let mut attr = crate::mutex::attr_init();
    crate::mutex::attr_setrobust(&mut attr, 1).unwrap();
    let mut mutex = crate::mutex::Mutex::new();
    crate::mutex::init(&mut mutex, Some(&attr));
    assert_eq!(crate::mutex::lock(&kernel, &mutex), Ok(()));
    let pthread = crate::thread::current_pthread_mut(&kernel);
    let address = pthread as *mut raven_libc_tls::Pthread as usize;
    let peer_pthread = crate::thread::current_pthread_mut(&peer);
    let peer_address = peer_pthread as *mut raven_libc_tls::Pthread as usize;
    raw::set_links(peer_pthread, address, address);
    raw::set_links(pthread, peer_address, peer_address);
    raw::install_exit_hook(|code| std::panic::panic_any(code));
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| exit(&kernel, 0)));
    assert!(result.is_err());
    assert_eq!(
        mutex.lock_value() & crate::limits::OWNER_DIED,
        crate::limits::OWNER_DIED
    );
    raw::install_exit_hook(|_| -> ! {
        loop {
            std::thread::yield_now();
        }
    });
}
