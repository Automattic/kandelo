use super::*;
use wasm_posix_shared::epoll::*;

fn batch(p: &mut Process, h: &mut MockHostIO, ep: i32, max: i32) -> Vec<(u32, u64)> {
    sys_epoll_pwait(p, h, ep, max, 0, None).unwrap().1
}

#[test]
fn epoll_pwait_mask_ready_and_zero_timeout_restore_before_pending_signal() {
    use crate::signal::{sig_bit, SignalMaskWaitKind};
    use wasm_posix_shared::signal::SIGUSR1;

    for preinstalled in [false, true] {
        for ready in [false, true] {
            let mut p = Process::new(119);
            let mut h = MockHostIO::new();
            let tid = current_tid_for_process(&p);
            let original = sig_bit(SIGUSR1);
            p.set_blocked_for(tid, original);
            assert!(p.raise_signal(SIGUSR1));
            let ep = sys_epoll_create1(&mut p, 0).unwrap();
            let fd = sys_eventfd2(&mut p, u32::from(ready), 0).unwrap();
            sys_epoll_ctl(&mut p, ep, 1, fd, EPOLLIN | EPOLLET | EPOLLONESHOT, 9).unwrap();
            let mask = if preinstalled {
                p.enter_signal_mask_wait_for(tid, SignalMaskWaitKind::EpollPwait, 0);
                None
            } else {
                Some(0)
            };
            let result = sys_epoll_pwait(&mut p, &mut h, ep, 1, 0, mask).unwrap();
            assert_eq!(result.1, if ready { vec![(EPOLLIN, 9)] } else { vec![] });
            assert_eq!(p.blocked_for(tid), original);
            assert_eq!(p.mask_wait_depth_for(tid), 0);
            assert!(p.signal_pending_for(tid, SIGUSR1));
            assert_eq!(p.deliverable_for(tid), 0);

            // A completed ready batch stays consumed. Only a subsequent
            // blocking call with the temporary mask can deliver this signal.
            assert_eq!(
                sys_epoll_pwait(&mut p, &mut h, ep, 1, -1, Some(0)),
                Err(Errno::EINTR)
            );
            assert_eq!(p.blocked_for(tid), 0);
            assert_eq!(p.mask_wait_depth_for(tid), 1);
            p.finish_signal_mask_wait_for(tid, SignalMaskWaitKind::EpollPwait);
        }
    }
}

#[test]
fn epoll_pwait_mask_validation_errors_restore_host_scope() {
    use crate::signal::{sig_bit, SignalMaskWaitKind};
    use wasm_posix_shared::signal::SIGUSR1;

    for preinstalled in [false, true] {
        let mut p = Process::new(120);
        let mut h = MockHostIO::new();
        let tid = current_tid_for_process(&p);
        let original = sig_bit(SIGUSR1);
        p.set_blocked_for(tid, original);
        assert!(p.raise_signal(SIGUSR1));
        let ep = sys_epoll_create1(&mut p, 0).unwrap();
        for (fd, max, error) in [(-1, 1, Errno::EBADF), (ep, 0, Errno::EINVAL)] {
            let mask = if preinstalled {
                p.enter_signal_mask_wait_for(tid, SignalMaskWaitKind::EpollPwait, 0);
                None
            } else {
                Some(0)
            };
            assert_eq!(
                sys_epoll_pwait(&mut p, &mut h, fd, max, -1, mask),
                Err(error)
            );
            assert_eq!(p.blocked_for(tid), original);
            assert_eq!(p.mask_wait_depth_for(tid), 0);
            assert!(p.signal_pending_for(tid, SIGUSR1));
            assert!(p.epoll_waits.is_empty());
        }
    }
}

#[test]
fn epoll_edges_track_new_arrivals_without_a_not_ready_wait() {
    let mut p = Process::new(100);
    let mut h = MockHostIO::new();
    let (r, w) = sys_pipe2(&mut p, O_NONBLOCK).unwrap();
    let ep = sys_epoll_create1(&mut p, 0).unwrap();
    sys_write(&mut p, &mut h, w, b"a").unwrap();
    sys_epoll_ctl(&mut p, ep, 1, r, EPOLLIN | EPOLLET, 0xfedc_ba98_7654_3210).unwrap();
    assert_eq!(
        batch(&mut p, &mut h, ep, 1),
        [(EPOLLIN, 0xfedc_ba98_7654_3210)]
    );
    assert!(batch(&mut p, &mut h, ep, 1).is_empty());
    sys_write(&mut p, &mut h, w, b"b").unwrap();
    assert_eq!(
        batch(&mut p, &mut h, ep, 1).len(),
        1,
        "new arrival while still readable"
    );
    let mut buf = [0; 8];
    assert_eq!(sys_read(&mut p, &mut h, r, &mut buf), Ok(2));
    assert_eq!(sys_read(&mut p, &mut h, r, &mut buf), Err(Errno::EAGAIN));
    sys_write(&mut p, &mut h, w, b"c").unwrap();
    assert_eq!(
        batch(&mut p, &mut h, ep, 1).len(),
        1,
        "drain/refill between waits"
    );
    sys_write(&mut p, &mut h, w, b"d").unwrap();
    sys_read(&mut p, &mut h, r, &mut buf).unwrap();
    assert!(
        batch(&mut p, &mut h, ep, 1).is_empty(),
        "stale candidates are rechecked"
    );
}

#[test]
fn epoll_oneshot_disables_and_mod_rearms_already_ready_state() {
    for mode in [0, EPOLLET] {
        let mut p = Process::new(101);
        let mut h = MockHostIO::new();
        let fd = sys_eventfd2(&mut p, 1, 0).unwrap();
        let ep = sys_epoll_create1(&mut p, 0).unwrap();
        sys_epoll_ctl(&mut p, ep, 1, fd, EPOLLIN | EPOLLONESHOT | mode, 7).unwrap();
        assert_eq!(batch(&mut p, &mut h, ep, 8), [(EPOLLIN, 7)]);
        sys_write(&mut p, &mut h, fd, &1u64.to_le_bytes()).unwrap();
        assert!(batch(&mut p, &mut h, ep, 8).is_empty());
        sys_epoll_ctl(&mut p, ep, 3, fd, EPOLLIN | EPOLLONESHOT | mode, 8).unwrap();
        assert_eq!(batch(&mut p, &mut h, ep, 8), [(EPOLLIN, 8)]);
    }
}

#[test]
fn epoll_eventfd_read_wakes_writers_without_fabricating_a_read_edge() {
    let mut p = Process::new(102);
    let mut h = MockHostIO::new();
    let fd = sys_eventfd2(&mut p, 2, 1).unwrap();
    let ep = sys_epoll_create1(&mut p, 0).unwrap();
    sys_epoll_ctl(&mut p, ep, 1, fd, EPOLLIN | EPOLLET, 1).unwrap();
    assert_eq!(batch(&mut p, &mut h, ep, 1).len(), 1);
    sys_read(&mut p, &mut h, fd, &mut [0; 8]).unwrap();
    assert!(batch(&mut p, &mut h, ep, 1).is_empty());
    sys_write(&mut p, &mut h, fd, &1u64.to_le_bytes()).unwrap();
    assert_eq!(batch(&mut p, &mut h, ep, 1).len(), 1);
}

#[test]
fn epoll_level_batches_round_robin_and_do_not_duplicate_an_interest() {
    let mut p = Process::new(103);
    let mut h = MockHostIO::new();
    let ep = sys_epoll_create1(&mut p, 0).unwrap();
    for tag in 1..=3 {
        let fd = sys_eventfd2(&mut p, 1, 0).unwrap();
        sys_epoll_ctl(&mut p, ep, 1, fd, EPOLLIN, tag).unwrap();
    }
    let seen: Vec<u64> = (0..6).map(|_| batch(&mut p, &mut h, ep, 1)[0].1).collect();
    assert_eq!(seen, [1, 2, 3, 1, 2, 3]);
    assert_eq!(batch(&mut p, &mut h, ep, 99).len(), 3);
}

#[test]
fn epoll_socket_write_band_edges_follow_backpressure_and_receiver_lifetime() {
    for kind in [1, 2] {
        for close_receiver in [false, true] {
            let mut p = Process::new(123);
            let mut h = MockHostIO::new();
            let (a, b) = sys_socketpair(&mut p, &mut h, 1, kind | 0x800, 0).unwrap();
            let data = [1; 4096];
            for _ in 0..1024 {
                match sys_write(&mut p, &mut h, a, &data) {
                    Ok(n) => assert!(n > 0),
                    Err(Errno::EAGAIN) => break,
                    other => panic!("unexpected fill result: {other:?}"),
                }
            }
            assert_eq!(sys_write(&mut p, &mut h, a, &data), Err(Errno::EAGAIN));
            let ep = sys_epoll_create1(&mut p, 0).unwrap();
            sys_epoll_ctl(&mut p, ep, 1, a, EPOLLWRBAND | EPOLLET, 10).unwrap();
            assert!(batch(&mut p, &mut h, ep, 1).is_empty());
            if close_receiver {
                let alias = sys_dup(&mut p, b).unwrap();
                sys_close(&mut p, &mut h, b).unwrap();
                assert!(batch(&mut p, &mut h, ep, 1).is_empty());
                sys_close(&mut p, &mut h, alias).unwrap();
            } else {
                loop {
                    match sys_read(&mut p, &mut h, b, &mut [0; 4096]) {
                        Ok(n) => assert!(n > 0),
                        Err(Errno::EAGAIN) => break,
                        other => panic!("unexpected drain result: {other:?}"),
                    }
                }
            }
            let ready = batch(&mut p, &mut h, ep, 1);
            assert_eq!(ready.len(), 1, "kind={kind} close={close_receiver}");
            assert_ne!(ready[0].0 & EPOLLWRBAND, 0);
            assert_eq!(ready[0].1, 10);
        }
    }
}

#[test]
fn epoll_socket_shutdown_reports_linux_ready_masks() {
    let writable = EPOLLOUT | EPOLLWRNORM | EPOLLWRBAND;
    let readable = EPOLLIN | EPOLLRDNORM | EPOLLRDHUP;
    for kind in [1, 2] {
        for (side, how, mut expected) in [
            (0, 0, readable | writable),
            (0, 1, writable),
            (0, 2, readable | writable | EPOLLHUP),
            (1, 0, writable),
            (1, 1, readable | writable),
            (1, 2, readable | writable | EPOLLHUP),
            (1, 3, readable | writable | EPOLLHUP),
        ] {
            if kind == 2 && side == 1 {
                expected = writable;
            }
            let mut p = Process::new(121);
            let mut h = MockHostIO::new();
            let (a, b) = sys_socketpair(&mut p, &mut h, 1, kind | 0x800, 0).unwrap();
            let ep = sys_epoll_create1(&mut p, 0).unwrap();
            sys_epoll_ctl(&mut p, ep, 1, a, readable | writable, 7).unwrap();
            let target = if side == 0 { a } else { b };
            if how == 3 {
                sys_close(&mut p, &mut h, target).unwrap();
            } else {
                sys_shutdown(&mut p, target, how).unwrap();
            }
            assert_eq!(
                batch(&mut p, &mut h, ep, 1),
                [(expected, 7)],
                "kind={kind} side={side} how={how}"
            );
        }
    }
}

#[test]
fn epoll_unconnected_socket_masks_match_the_protocol() {
    for domain in [1, 2] {
        for kind in [1, 2] {
            let mut p = Process::new(122);
            let mut h = MockHostIO::new();
            let fd = sys_socket(&mut p, &mut h, domain, kind | 0x800, 0).unwrap();
            let ep = sys_epoll_create1(&mut p, 0).unwrap();
            let requested =
                EPOLLIN | EPOLLOUT | EPOLLRDHUP | EPOLLRDNORM | EPOLLWRNORM | EPOLLWRBAND;
            sys_epoll_ctl(&mut p, ep, 1, fd, requested, 8).unwrap();
            let mut expected = EPOLLOUT | EPOLLWRNORM;
            if domain == 1 || kind == 2 {
                expected |= EPOLLWRBAND;
            }
            if kind == 1 {
                expected |= EPOLLHUP;
            }
            assert_eq!(
                batch(&mut p, &mut h, ep, 1),
                [(expected, 8)],
                "domain={domain} kind={kind}"
            );
        }
    }
}

#[test]
fn epoll_half_close_is_requested_rdhup_not_full_hangup() {
    let mut p = Process::new(104);
    let mut h = MockHostIO::new();
    let (a, b) = sys_socketpair(&mut p, &mut h, 1, 1 | 0x800, 0).unwrap();
    let ep = sys_epoll_create1(&mut p, 0).unwrap();
    sys_epoll_ctl(
        &mut p,
        ep,
        1,
        a,
        EPOLLIN | EPOLLOUT | EPOLLRDHUP | EPOLLET,
        1,
    )
    .unwrap();
    assert_eq!(batch(&mut p, &mut h, ep, 1), [(EPOLLOUT, 1)]);
    sys_write(&mut p, &mut h, b, b"x").unwrap();
    sys_shutdown(&mut p, b, 1).unwrap();
    let events = batch(&mut p, &mut h, ep, 1)[0].0;
    assert_eq!(events, EPOLLIN | EPOLLOUT | EPOLLRDHUP);
    sys_read(&mut p, &mut h, a, &mut [0; 1]).unwrap();
    assert_eq!(sys_read(&mut p, &mut h, a, &mut [0; 1]), Ok(0));
    sys_epoll_ctl(&mut p, ep, 3, a, EPOLLIN, 2).unwrap();
    assert_eq!(batch(&mut p, &mut h, ep, 1), [(EPOLLIN, 2)]);
    sys_close(&mut p, &mut h, b).unwrap();
    assert_eq!(batch(&mut p, &mut h, ep, 1)[0].0, EPOLLIN | EPOLLHUP);
}

#[test]
fn epoll_hup_err_and_normal_alias_bits_preserve_requested_masks() {
    let mut p = Process::new(105);
    let mut h = MockHostIO::new();
    let (r, w) = sys_pipe2(&mut p, 0).unwrap();
    let ep = sys_epoll_create1(&mut p, 0).unwrap();
    sys_epoll_ctl(&mut p, ep, 1, r, EPOLLRDNORM, 1).unwrap();
    sys_write(&mut p, &mut h, w, b"x").unwrap();
    assert_eq!(batch(&mut p, &mut h, ep, 1), [(EPOLLRDNORM, 1)]);
    sys_close(&mut p, &mut h, w).unwrap();
    assert_eq!(batch(&mut p, &mut h, ep, 1), [(EPOLLRDNORM | EPOLLHUP, 1)]);
    let (r, w) = sys_pipe2(&mut p, 0).unwrap();
    sys_epoll_ctl(&mut p, ep, 1, w, 0, 2).unwrap();
    sys_close(&mut p, &mut h, r).unwrap();
    assert!(batch(&mut p, &mut h, ep, 8).contains(&(EPOLLERR, 2)));
}

#[test]
fn epoll_rejects_self_alias_cycles_and_excess_depth() {
    let mut p = Process::new(106);
    let a = sys_epoll_create1(&mut p, 0).unwrap();
    let alias = sys_dup(&mut p, a).unwrap();
    assert_eq!(
        sys_epoll_ctl(&mut p, a, 1, alias, EPOLLIN, 1),
        Err(Errno::EINVAL)
    );
    let b = sys_epoll_create1(&mut p, 0).unwrap();
    sys_epoll_ctl(&mut p, a, 1, b, EPOLLIN, 1).unwrap();
    assert_eq!(
        sys_epoll_ctl(&mut p, b, 1, a, EPOLLIN, 1),
        Err(Errno::ELOOP)
    );
    let mut prev = b;
    for _ in 0..3 {
        let next = sys_epoll_create1(&mut p, 0).unwrap();
        sys_epoll_ctl(&mut p, prev, 1, next, EPOLLIN, 1).unwrap();
        prev = next;
    }
    let sixth = sys_epoll_create1(&mut p, 0).unwrap();
    assert_eq!(
        sys_epoll_ctl(&mut p, prev, 1, sixth, EPOLLIN, 1),
        Err(Errno::ELOOP)
    );
}

#[test]
fn epoll_nested_oneshot_and_edges_are_pollable_without_consuming() {
    let mut p = Process::new(107);
    let mut h = MockHostIO::new();
    let fd = sys_eventfd2(&mut p, 1, 0).unwrap();
    let inner = sys_epoll_create1(&mut p, 0).unwrap();
    let outer = sys_epoll_create1(&mut p, 0).unwrap();
    sys_epoll_ctl(&mut p, inner, 1, fd, EPOLLIN | EPOLLONESHOT, 1).unwrap();
    sys_epoll_ctl(&mut p, outer, 1, inner, EPOLLIN | EPOLLET, 2).unwrap();
    assert_eq!(batch(&mut p, &mut h, outer, 1), [(EPOLLIN, 2)]);
    assert_eq!(batch(&mut p, &mut h, inner, 1), [(EPOLLIN, 1)]);
    assert!(batch(&mut p, &mut h, outer, 1).is_empty());
    sys_epoll_ctl(&mut p, inner, 3, fd, EPOLLIN | EPOLLONESHOT, 3).unwrap();
    assert_eq!(batch(&mut p, &mut h, outer, 1), [(EPOLLIN, 2)]);
}

#[test]
fn epoll_rejects_unpollable_files_and_invalid_exclusive_combinations() {
    let mut p = Process::new(108);
    let ep = sys_epoll_create1(&mut p, 0).unwrap();
    let mem = sys_memfd_create(&mut p, b"unpollable", 0).unwrap();
    assert_eq!(
        sys_epoll_ctl(&mut p, ep, 1, mem, EPOLLIN, 1),
        Err(Errno::EPERM)
    );
    let fd = sys_eventfd2(&mut p, 0, 0).unwrap();
    for bits in [EPOLLONESHOT, EPOLLRDHUP, EPOLLPRI, EPOLLRDNORM] {
        assert_eq!(
            sys_epoll_ctl(&mut p, ep, 1, fd, EPOLLEXCLUSIVE | bits, 1),
            Err(Errno::EINVAL)
        );
    }
    sys_epoll_ctl(&mut p, ep, 1, fd, EPOLLIN | EPOLLEXCLUSIVE, 1).unwrap();
    assert_eq!(
        sys_epoll_ctl(&mut p, ep, 3, fd, EPOLLIN, 1),
        Err(Errno::EINVAL)
    );
    sys_epoll_ctl(&mut p, ep, 2, fd, 0, 0).unwrap();
}

#[test]
fn epoll_wait_keeps_description_when_another_thread_reuses_its_fd() {
    let mut p = Process::new(109);
    let mut h = MockHostIO::new();
    let fd = sys_eventfd2(&mut p, 0, 0).unwrap();
    let ep = sys_epoll_create1(&mut p, 0).unwrap();
    sys_epoll_ctl(&mut p, ep, 1, fd, EPOLLIN, 1).unwrap();
    assert_eq!(
        sys_epoll_pwait(&mut p, &mut h, ep, 1, -1, None),
        Err(Errno::EAGAIN)
    );
    sys_close(&mut p, &mut h, ep).unwrap();
    assert_eq!(sys_epoll_create1(&mut p, 0).unwrap(), ep);
    sys_write(&mut p, &mut h, fd, &1u64.to_le_bytes()).unwrap();
    assert_eq!(batch(&mut p, &mut h, ep, 1), [(EPOLLIN, 1)]);
    assert!(p.epoll_waits.is_empty());
    assert!(
        batch(&mut p, &mut h, ep, 1).is_empty(),
        "next call uses the new description"
    );
}

#[test]
fn epoll_empty_wait_parks_then_observes_registration() {
    let mut p = Process::new(110);
    let mut h = MockHostIO::new();
    let ep = sys_epoll_create1(&mut p, 0).unwrap();
    assert_eq!(
        sys_epoll_pwait(&mut p, &mut h, ep, 1, 100, None),
        Err(Errno::EAGAIN)
    );
    let fd = sys_eventfd2(&mut p, 1, 0).unwrap();
    sys_epoll_ctl(&mut p, ep, 1, fd, EPOLLIN, 1).unwrap();
    assert_eq!(batch(&mut p, &mut h, ep, 1), [(EPOLLIN, 1)]);
}

#[test]
fn epoll_delivers_a_registration_held_only_in_a_sibling_process() {
    let mut parent = Process::new(111);
    let mut h = MockHostIO::new();
    let (r, w) = sys_pipe2(&mut parent, 0).unwrap();
    let ep = sys_epoll_create1(&mut parent, 0).unwrap();
    sys_epoll_ctl(&mut parent, ep, 1, r, EPOLLIN | EPOLLET, 77).unwrap();
    let mut child = fork_child_of(&parent, 112);
    child
        .ofd_table
        .link_shared_states_from(&parent.ofd_table, |_| panic!("no DRI fixture"))
        .unwrap();
    sys_close(&mut parent, &mut h, r).unwrap();
    sys_write(&mut parent, &mut h, w, b"x").unwrap();
    let events =
        sys_epoll_pwait_with_peers(&mut parent, &mut h, ep, 1, 0, None, &mut [&mut child]).unwrap();
    assert_eq!(events.1, [(EPOLLIN, 77)]);
    sys_close(&mut child, &mut h, r).unwrap();
    let idx = epoll_index(&parent, ep).unwrap();
    assert!(
        epoll_interests(idx).is_empty(),
        "final OFD release removes the registration"
    );
}

#[test]
fn epoll_exclusive_wakes_a_sleeper_even_if_an_earlier_instance_is_idle() {
    let mut p = Process::new(113);
    let mut h = MockHostIO::new();
    let fd = sys_eventfd2(&mut p, 0, 0).unwrap();
    let idle = sys_epoll_create1(&mut p, 0).unwrap();
    let sleeping = sys_epoll_create1(&mut p, 0).unwrap();
    for ep in [idle, sleeping] {
        sys_epoll_ctl(&mut p, ep, 1, fd, EPOLLIN | EPOLLEXCLUSIVE, 1).unwrap();
    }
    assert!(batch(&mut p, &mut h, idle, 1).is_empty());
    assert_eq!(
        sys_epoll_pwait(&mut p, &mut h, sleeping, 1, -1, None),
        Err(Errno::EAGAIN)
    );
    sys_write(&mut p, &mut h, fd, &1u64.to_le_bytes()).unwrap();
    assert_eq!(batch(&mut p, &mut h, sleeping, 1), [(EPOLLIN, 1)]);
}

#[test]
fn epoll_forked_stream_shutdown_uses_the_shared_connection_half() {
    let mut p = Process::new(114);
    let mut h = MockHostIO::new();
    let (a, b) = sys_socketpair(&mut p, &mut h, 1, 1 | 0x800, 0).unwrap();
    let ep = sys_epoll_create1(&mut p, 0).unwrap();
    sys_epoll_ctl(&mut p, ep, 1, a, EPOLLIN | EPOLLRDHUP | EPOLLET, 1).unwrap();
    let mut child = fork_child_of(&p, 115);
    child
        .ofd_table
        .link_shared_states_from(&p.ofd_table, |_| panic!("no DRI fixture"))
        .unwrap();
    sys_shutdown(&mut child, b, 1).unwrap();
    assert_eq!(batch(&mut p, &mut h, ep, 1), [(EPOLLIN | EPOLLRDHUP, 1)]);
    assert_eq!(sys_read(&mut p, &mut h, a, &mut [0; 1]), Ok(0));
    assert_eq!(
        sys_send(
            &mut p,
            &mut h,
            b,
            b"x",
            wasm_posix_shared::socket::MSG_NOSIGNAL
        ),
        Err(Errno::EPIPE)
    );
}

#[test]
fn epoll_eventfd_normal_alias_is_not_an_invented_readiness_bit() {
    let mut p = Process::new(116);
    let mut h = MockHostIO::new();
    let fd = sys_eventfd2(&mut p, 1, 0).unwrap();
    let ep = sys_epoll_create1(&mut p, 0).unwrap();
    sys_epoll_ctl(&mut p, ep, 1, fd, EPOLLRDNORM | EPOLLWRNORM, 1).unwrap();
    assert!(batch(&mut p, &mut h, ep, 1).is_empty());
}

#[test]
fn epoll_fd_exhaustion_does_not_leak_instances() {
    let mut p = Process::new(117);
    let before = crate::descriptor_backing::with_epolls(|t| t.iter_mut().count());
    sys_setrlimit(&mut p, wasm_posix_shared::rlimit::RLIMIT_NOFILE, 3, 3).unwrap();
    for _ in 0..3 {
        assert_eq!(sys_epoll_create1(&mut p, 0), Err(Errno::EMFILE));
    }
    assert_eq!(
        crate::descriptor_backing::with_epolls(|t| t.iter_mut().count()),
        before
    );
}

#[test]
fn epoll_old_wait_retirement_cannot_cancel_a_later_call() {
    let mut p = Process::new(118);
    let mut h = MockHostIO::new();
    let ep = sys_epoll_create1(&mut p, 0).unwrap();
    assert_eq!(
        sys_epoll_pwait(&mut p, &mut h, ep, 1, -1, None),
        Err(Errno::EAGAIN)
    );
    let tid = current_tid_for_process(&p);
    let old = p.epoll_waits[0].1.token;
    crate::epoll::finish_wait(&mut p, tid);
    assert_eq!(
        sys_epoll_pwait(&mut p, &mut h, ep, 1, -1, None),
        Err(Errno::EAGAIN)
    );
    crate::epoll::finish_wait_token(&mut p, tid, old);
    assert_eq!(p.epoll_waits.len(), 1);
    assert_ne!(p.epoll_waits[0].1.token, old);
}

#[test]
fn epoll_reports_exchange_stream_end_failure_and_seal() {
    // Kandelo exchange streams change a pipe's state without closing an end:
    // the host finishes or fails its writes while holding the writer, and a
    // published output seals its writers. Each is a readiness edge, so a
    // waiter that asked only for the implicit HUP and ERR must see it.
    let mut p = Process::new(130);
    let mut h = MockHostIO::new();
    let pipe = |p: &Process, fd: i32| {
        let entry = p.fd_table.get(fd).unwrap();
        let ofd = p.ofd_table.get(entry.ofd_ref.0).unwrap();
        unsafe { crate::pipe::global_pipe_table().get_mut((-(ofd.host_handle + 1)) as usize) }
            .unwrap()
    };
    let ep = sys_epoll_create1(&mut p, 0).unwrap();
    let (finished, _w1) = sys_pipe2(&mut p, O_NONBLOCK).unwrap();
    let (failed, _w2) = sys_pipe2(&mut p, O_NONBLOCK).unwrap();
    let (_r3, sealed) = sys_pipe2(&mut p, O_NONBLOCK).unwrap();
    sys_epoll_ctl(&mut p, ep, 1, finished, EPOLLET, 1).unwrap();
    sys_epoll_ctl(&mut p, ep, 1, failed, EPOLLET, 2).unwrap();
    sys_epoll_ctl(&mut p, ep, 1, sealed, EPOLLET, 3).unwrap();
    assert!(batch(&mut p, &mut h, ep, 8).is_empty());

    pipe(&p, finished).finish_writes();
    assert_eq!(batch(&mut p, &mut h, ep, 8), [(EPOLLHUP, 1)]);
    pipe(&p, failed).fail_reads_after_buffered(Errno::EIO);
    assert_eq!(batch(&mut p, &mut h, ep, 8), [(EPOLLERR, 2)]);
    pipe(&p, sealed).seal_writes();
    assert_eq!(batch(&mut p, &mut h, ep, 8), [(EPOLLERR, 3)]);
    assert!(batch(&mut p, &mut h, ep, 8).is_empty(), "edge-triggered: each once");
}

fn retained_epoll_token(p: &Process) -> u64 {
    p.epoll_waits
        .iter()
        .find(|(tid, _)| *tid == current_tid_for_process(p))
        .unwrap()
        .1
        .token
}

#[test]
fn epoll_retry_probe_preserves_empty_wait_and_exact_task_authority() {
    let mut p = Process::new(140);
    let mut h = MockHostIO::new();
    let ep = sys_epoll_create1(&mut p, 0).unwrap();
    assert_eq!(
        sys_epoll_pwait(&mut p, &mut h, ep, 1, -1, None),
        Err(Errno::EAGAIN)
    );
    let tid = current_tid_for_process(&p);
    let token = retained_epoll_token(&p);
    let idx = p.epoll_waits[0].1.index;
    for _ in 0..3 {
        assert_eq!(
            epoll_wait_still_blocked(&mut p, &mut h, tid, token, &mut []),
            Ok(true)
        );
        assert_eq!(
            crate::descriptor_backing::with_epolls(|t| {
                let ep = t.get(idx).unwrap();
                (ep.cursor, ep.waiters)
            }),
            (0, 1)
        );
        assert_eq!(retained_epoll_token(&p), token);
    }
    for (wrong_tid, wrong_token) in [(0, token), (tid + 1, token), (tid, 0), (tid, token + 1)] {
        assert_eq!(
            epoll_wait_still_blocked(&mut p, &mut h, wrong_tid, wrong_token, &mut []),
            Ok(false)
        );
    }
    p.state = crate::process::ProcessState::Stopped;
    assert_eq!(
        epoll_wait_still_blocked(&mut p, &mut h, tid, token, &mut []),
        Ok(false)
    );
    p.state = crate::process::ProcessState::Running;
    crate::epoll::finish_wait_token(&mut p, tid, token);
    assert_eq!(
        sys_epoll_pwait(&mut p, &mut h, ep, 1, -1, None),
        Err(Errno::EAGAIN)
    );
    assert_eq!(
        epoll_wait_still_blocked(&mut p, &mut h, tid, token, &mut []),
        Ok(false)
    );
    assert_ne!(retained_epoll_token(&p), token);
}

#[test]
fn epoll_retry_probe_never_consumes_edge_oneshot_or_round_robin_state() {
    for flags in [
        0,
        EPOLLET,
        EPOLLONESHOT,
        EPOLLET | EPOLLONESHOT,
        EPOLLEXCLUSIVE,
    ] {
        let mut p = Process::new(141);
        let mut h = MockHostIO::new();
        let ep = sys_epoll_create1(&mut p, 0).unwrap();
        let fd = sys_eventfd2(&mut p, 0, 0).unwrap();
        sys_epoll_ctl(&mut p, ep, 1, fd, EPOLLIN | flags, 81).unwrap();
        assert_eq!(
            sys_epoll_pwait(&mut p, &mut h, ep, 1, -1, None),
            Err(Errno::EAGAIN)
        );
        let token = retained_epoll_token(&p);
        let tid = current_tid_for_process(&p);
        assert_eq!(
            epoll_wait_still_blocked(&mut p, &mut h, tid, token, &mut []),
            Ok(true)
        );
        sys_write(&mut p, &mut h, fd, &1u64.to_le_bytes()).unwrap();
        let idx = p.epoll_waits[0].1.index;
        let before = crate::descriptor_backing::with_epolls(|t| {
            let ep = t.get(idx).unwrap();
            (
                ep.cursor,
                ep.waiters,
                ep.interests[0].pending,
                ep.interests[0].disabled,
            )
        });
        for _ in 0..3 {
            assert_eq!(
                epoll_wait_still_blocked(&mut p, &mut h, tid, token, &mut []),
                Ok(false)
            );
        }
        assert_eq!(
            crate::descriptor_backing::with_epolls(|t| {
                let ep = t.get(idx).unwrap();
                (
                    ep.cursor,
                    ep.waiters,
                    ep.interests[0].pending,
                    ep.interests[0].disabled,
                )
            }),
            before
        );
        assert_eq!(batch(&mut p, &mut h, ep, 1), [(EPOLLIN, 81)]);
        if flags & (EPOLLET | EPOLLONESHOT) != 0 {
            assert!(batch(&mut p, &mut h, ep, 1).is_empty());
        }
    }
}

#[test]
fn epoll_retry_probe_uses_retained_description_after_epfd_reuse() {
    let mut p = Process::new(142);
    let mut h = MockHostIO::new();
    let fd = sys_eventfd2(&mut p, 0, 0).unwrap();
    let ep = sys_epoll_create1(&mut p, 0).unwrap();
    sys_epoll_ctl(&mut p, ep, 1, fd, EPOLLIN, 32).unwrap();
    assert_eq!(
        sys_epoll_pwait(&mut p, &mut h, ep, 1, -1, None),
        Err(Errno::EAGAIN)
    );
    let tid = current_tid_for_process(&p);
    let token = retained_epoll_token(&p);
    sys_close(&mut p, &mut h, ep).unwrap();
    assert_eq!(sys_epoll_create1(&mut p, 0).unwrap(), ep);
    let replacement_fd = sys_eventfd2(&mut p, 1, 0).unwrap();
    sys_epoll_ctl(&mut p, ep, 1, replacement_fd, EPOLLIN, 99).unwrap();
    assert_eq!(
        epoll_wait_still_blocked(&mut p, &mut h, tid, token, &mut []),
        Ok(true)
    );
    sys_write(&mut p, &mut h, fd, &1u64.to_le_bytes()).unwrap();
    assert_eq!(
        epoll_wait_still_blocked(&mut p, &mut h, tid, token, &mut []),
        Ok(false)
    );
    assert_eq!(batch(&mut p, &mut h, ep, 1), [(EPOLLIN, 32)]);
    assert_eq!(batch(&mut p, &mut h, ep, 1), [(EPOLLIN, 99)]);
}

#[test]
fn epoll_retry_probe_propagates_nested_timer_errors_and_refreshes_expiry() {
    let mut p = Process::new(143);
    let mut h = MockHostIO::new();
    h.clock_time = (100, 0);
    let timer = sys_timerfd_create(&mut p, 0, 0).unwrap();
    sys_timerfd_settime(&mut p, &mut h, timer, 0, 0, 0, 5, 0).unwrap();
    let child = sys_epoll_create1(&mut p, 0).unwrap();
    let ep = sys_epoll_create1(&mut p, 0).unwrap();
    sys_epoll_ctl(&mut p, child, 1, timer, EPOLLIN | EPOLLET | EPOLLONESHOT, 1).unwrap();
    sys_epoll_ctl(&mut p, ep, 1, child, EPOLLIN | EPOLLET, 2).unwrap();
    assert_eq!(
        sys_epoll_pwait(&mut p, &mut h, ep, 1, -1, None),
        Err(Errno::EAGAIN)
    );
    let tid = current_tid_for_process(&p);
    let token = retained_epoll_token(&p);
    assert_eq!(
        epoll_wait_still_blocked(&mut p, &mut h, tid, token, &mut []),
        Ok(true)
    );
    h.clock_error = Some(Errno::EIO);
    assert_eq!(
        epoll_wait_still_blocked(&mut p, &mut h, tid, token, &mut []),
        Err(Errno::EIO)
    );
    h.clock_error = None;
    h.clock_time = (105, 0);
    for _ in 0..2 {
        assert_eq!(
            epoll_wait_still_blocked(&mut p, &mut h, tid, token, &mut []),
            Ok(false)
        );
    }
    assert_eq!(batch(&mut p, &mut h, ep, 1), [(EPOLLIN, 2)]);
    assert_eq!(batch(&mut p, &mut h, child, 1), [(EPOLLIN, 1)]);
    assert!(batch(&mut p, &mut h, child, 1).is_empty());
    assert_eq!(sys_read(&mut p, &mut h, timer, &mut [0; 8]), Ok(8));
}

#[test]
fn epoll_retry_probe_preserves_signal_mask_and_pending_signal() {
    use crate::signal::sig_bit;
    use wasm_posix_shared::signal::SIGUSR1;
    let mut p = Process::new(144);
    let mut h = MockHostIO::new();
    let tid = current_tid_for_process(&p);
    p.set_blocked_for(tid, sig_bit(SIGUSR1));
    let ep = sys_epoll_create1(&mut p, 0).unwrap();
    assert_eq!(
        sys_epoll_pwait(&mut p, &mut h, ep, 1, -1, Some(0)),
        Err(Errno::EAGAIN)
    );
    let token = retained_epoll_token(&p);
    assert!(p.raise_signal(SIGUSR1));
    assert_eq!(
        epoll_wait_still_blocked(&mut p, &mut h, tid, token, &mut []),
        Ok(false)
    );
    assert!(p.signal_pending_for(tid, SIGUSR1));
    assert_eq!(p.mask_wait_depth_for(tid), 1);
    assert_eq!(p.blocked_for(tid), 0);
    assert_eq!(retained_epoll_token(&p), token);
}

#[test]
fn epoll_retry_probe_requires_live_source_authority_and_observes_peer_pipe() {
    let mut p = Process::new(145);
    let mut h = MockHostIO::new();
    let (r, w) = sys_pipe2(&mut p, 0).unwrap();
    let ep = sys_epoll_create1(&mut p, 0).unwrap();
    sys_epoll_ctl(&mut p, ep, 1, r, EPOLLIN | EPOLLET, 12).unwrap();
    let mut peer = fork_child_of(&p, 146);
    peer.ofd_table
        .link_shared_states_from(&p.ofd_table, |_| panic!("no DRI"))
        .unwrap();
    assert_eq!(
        sys_epoll_pwait(&mut p, &mut h, ep, 1, -1, None),
        Err(Errno::EAGAIN)
    );
    let tid = current_tid_for_process(&p);
    let token = retained_epoll_token(&p);
    sys_close(&mut p, &mut h, r).unwrap();
    assert_eq!(
        epoll_wait_still_blocked(&mut p, &mut h, tid, token, &mut []),
        Err(Errno::EOPNOTSUPP)
    );
    assert_eq!(
        epoll_wait_still_blocked(&mut p, &mut h, tid, token, &mut [&mut peer]),
        Ok(true)
    );
    sys_write(&mut p, &mut h, w, b"x").unwrap();
    assert_eq!(
        epoll_wait_still_blocked(&mut p, &mut h, tid, token, &mut [&mut peer]),
        Ok(false)
    );
    assert_eq!(
        sys_epoll_pwait_with_peers(&mut p, &mut h, ep, 1, 0, None, &mut [&mut peer])
            .unwrap()
            .1,
        [(EPOLLIN, 12)]
    );
}

#[test]
fn epoll_retry_probe_does_not_clear_an_undelivered_stale_candidate() {
    let mut p = Process::new(147);
    let mut h = MockHostIO::new();
    let (r, w) = sys_pipe2(&mut p, 0).unwrap();
    let ep = sys_epoll_create1(&mut p, 0).unwrap();
    sys_epoll_ctl(&mut p, ep, 1, r, EPOLLIN | EPOLLET, 62).unwrap();
    assert_eq!(
        sys_epoll_pwait(&mut p, &mut h, ep, 1, -1, None),
        Err(Errno::EAGAIN)
    );
    let token = retained_epoll_token(&p);
    let tid = current_tid_for_process(&p);
    let idx = p.epoll_waits[0].1.index;
    sys_write(&mut p, &mut h, w, b"x").unwrap();
    sys_read(&mut p, &mut h, r, &mut [0; 1]).unwrap();
    assert!(crate::descriptor_backing::with_epolls(|t| t
        .get(idx)
        .unwrap()
        .interests[0]
        .pending));
    assert_eq!(
        epoll_wait_still_blocked(&mut p, &mut h, tid, token, &mut []),
        Ok(true)
    );
    assert!(crate::descriptor_backing::with_epolls(|t| t
        .get(idx)
        .unwrap()
        .interests[0]
        .pending));
    sys_write(&mut p, &mut h, w, b"y").unwrap();
    assert_eq!(batch(&mut p, &mut h, ep, 1), [(EPOLLIN, 62)]);
}

#[test]
fn epoll_waits_for_a_connection_to_the_outside() {
    use wasm_posix_shared::socket::{AF_INET, SOCK_NONBLOCK, SOCK_STREAM};
    let mut p = Process::new(148);
    let mut h = MockHostIO::new();
    h.net_connect_result = Ok(());
    h.net_connect_status_result = Err(Errno::EAGAIN);
    let fd = sys_socket(&mut p, &mut h, AF_INET, SOCK_STREAM | SOCK_NONBLOCK, 0).unwrap();
    let addr = [
        AF_INET as u8,
        0,
        0,
        80,
        203,
        0,
        113,
        7,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
    ];
    assert_eq!(
        sys_connect(&mut p, &mut h, fd, &addr),
        Err(Errno::EINPROGRESS)
    );
    let ep = sys_epoll_create1(&mut p, 0).unwrap();
    sys_epoll_ctl(&mut p, ep, 1, fd, EPOLLOUT, 19).unwrap();
    assert_eq!(
        sys_epoll_pwait(&mut p, &mut h, ep, 1, -1, None),
        Err(Errno::EAGAIN)
    );
    let token = retained_epoll_token(&p);
    let tid = current_tid_for_process(&p);
    assert_eq!(
        epoll_wait_still_blocked(&mut p, &mut h, tid, token, &mut []),
        Ok(true)
    );
    assert_eq!(retained_epoll_token(&p), token);
    h.net_connect_status_result = Ok(());
    h.pump();
    assert_eq!(epoll_wait_still_blocked(&mut p, &mut h, tid, token, &mut []), Ok(false));
}

/// The scheduler's view of one timer, robust to timerfds other tests armed in
/// the shared backing table: those can only make the earliest deadline
/// earlier, never later.
fn timerfd_backing_index(p: &Process, fd: i32) -> usize {
    let entry = p.fd_table.get(fd).unwrap();
    let ofd = p.ofd_table.get(entry.ofd_ref.0).unwrap();
    (-(ofd.host_handle + 1)) as usize
}

fn drain_wake_records() -> Vec<(u32, u8)> {
    let mut out = [0u8; 64 * wasm_posix_shared::wakeup_event_wire::RECORD_BYTES];
    let n = crate::wakeup::drain(&mut out, 64) as usize;
    (0..n)
        .map(|i| {
            let off = i * wasm_posix_shared::wakeup_event_wire::RECORD_BYTES;
            (
                u32::from_le_bytes(out[off..off + 4].try_into().unwrap()),
                out[off + wasm_posix_shared::wakeup_event_wire::TYPE_OFFSET],
            )
        })
        .collect()
}

#[test]
fn timerfd_expiry_is_a_scheduled_readiness_event_for_blocked_epoll() {
    use wasm_posix_shared::wakeup_event_wire::{IDX_FENCE_READY, TYPE_READABLE, TYPE_WAIT_COMPLETE};
    let mut p = Process::new(171);
    let mut h = MockHostIO::new();
    h.clock_time = (1_000, 0);
    drain_wake_records();
    let timer = sys_timerfd_create(&mut p, 0, 0).unwrap();
    // Arming asks the host to re-read the kernel's next deadline.
    sys_timerfd_settime(&mut p, &mut h, timer, 0, 0, 0, 0, 500_000).unwrap();
    assert_eq!(drain_wake_records(), [(0, TYPE_WAIT_COMPLETE)]);
    let deadline_ns = timerfd_next_timeout_ns(&mut h).expect("armed timer is scheduled");
    assert!(deadline_ns <= 500_000, "{deadline_ns}");

    let ep = sys_epoll_create1(&mut p, 0).unwrap();
    sys_epoll_ctl(&mut p, ep, 1, timer, EPOLLIN, 7).unwrap();
    assert_eq!(sys_epoll_pwait(&mut p, &mut h, ep, 1, -1, None), Err(Errno::EAGAIN));
    let tid = current_tid_for_process(&p);
    let token = retained_epoll_token(&p);

    // Not yet due: firing accounts nothing for this timer.
    h.clock_time = (1_000, 400_000);
    timerfd_fire_due(&mut h);
    let idx = timerfd_backing_index(&p, timer);
    assert_eq!(
        crate::descriptor_backing::with_timerfds(|t| t.get(idx).unwrap().expirations),
        0
    );

    // Due: the expiry is accounted without anyone reading or polling the
    // descriptor, the blocked epoll wait is no longer blocked, and the host is
    // told to run its broad retry.
    h.clock_time = (1_000, 500_000);
    drain_wake_records();
    assert!(timerfd_fire_due(&mut h));
    crate::wakeup::push_timer_expired();
    assert_eq!(drain_wake_records(), [(IDX_FENCE_READY, TYPE_READABLE)]);
    // Draining the record retires the request to re-enter for it.
    assert!(!crate::wakeup::take_unreported_timer_expiry());
    // An undrained one asks once, then never again.
    crate::wakeup::push_timer_expired();
    assert!(crate::wakeup::take_unreported_timer_expiry());
    assert!(!crate::wakeup::take_unreported_timer_expiry());
    assert_eq!(drain_wake_records(), [(IDX_FENCE_READY, TYPE_READABLE)]);
    assert_eq!(
        crate::descriptor_backing::with_timerfds(|t| t.get(idx).unwrap().expirations),
        1
    );
    assert_eq!(
        epoll_wait_still_blocked(&mut p, &mut h, tid, token, &mut []),
        Ok(false)
    );
    assert_eq!(batch(&mut p, &mut h, ep, 1), [(EPOLLIN, 7)]);
    let mut count = [0u8; 8];
    assert_eq!(sys_read(&mut p, &mut h, timer, &mut count), Ok(8));
    assert_eq!(u64::from_le_bytes(count), 1);
    // A fired one-shot timer is disarmed and leaves the schedule.
    assert_eq!(
        crate::descriptor_backing::with_timerfds(|t| {
            let tfd = t.get(idx).unwrap();
            (tfd.value_sec, tfd.value_nsec)
        }),
        (0, 0)
    );
}

#[test]
fn periodic_timerfd_stays_scheduled_and_counts_every_period() {
    let mut p = Process::new(172);
    let mut h = MockHostIO::new();
    h.clock_time = (2_000, 0);
    let timer = sys_timerfd_create(&mut p, 1, O_NONBLOCK).unwrap();
    // CLOCK_MONOTONIC, absolute first expiry, 2 ms period.
    sys_timerfd_settime(&mut p, &mut h, timer, 1, 0, 2_000_000, 2_000, 2_000_000).unwrap();
    let idx = timerfd_backing_index(&p, timer);
    h.clock_time = (2_000, 7_000_000);
    assert!(timerfd_fire_due(&mut h));
    let state = crate::descriptor_backing::with_timerfds(|t| {
        let tfd = t.get(idx).unwrap();
        (tfd.expirations, tfd.value_sec, tfd.value_nsec)
    });
    // Expiries at 2, 4 and 6 ms; the next one is 8 ms.
    assert_eq!(state, (3, 2_000, 8_000_000));
    let next = timerfd_next_timeout_ns(&mut h).unwrap();
    assert!(next <= 1_000_000, "{next}");
    assert!(!timerfd_fire_due_for_test(&mut h, idx));
    drain_wake_records();
}

fn timerfd_fire_due_for_test(h: &mut MockHostIO, idx: usize) -> bool {
    let before = crate::descriptor_backing::with_timerfds(|t| t.get(idx).unwrap().expirations);
    timerfd_fire_due(h);
    crate::descriptor_backing::with_timerfds(|t| t.get(idx).unwrap().expirations) != before
}

#[test]
fn timerfd_settime_rejects_invalid_time_values() {
    let mut p = Process::new(173);
    let mut h = MockHostIO::new();
    let timer = sys_timerfd_create(&mut p, 1, O_NONBLOCK).unwrap();
    for (isec, insec, vsec, vnsec) in [
        (0, -1, 1, 0),
        (0, 1_000_000_000, 1, 0),
        (-1, 0, 1, 0),
        (0, 0, 0, -1),
        (0, 0, 0, 1_000_000_000),
        (0, 0, -1, 0),
    ] {
        assert_eq!(
            sys_timerfd_settime(&mut p, &mut h, timer, 0, isec, insec, vsec, vnsec),
            Err(Errno::EINVAL),
            "{isec} {insec} {vsec} {vnsec}"
        );
    }
    // Rejected calls leave the timer disarmed.
    assert_eq!(
        sys_timerfd_gettime(&mut p, &mut h, timer),
        Ok((0, 0, 0, 0))
    );
    drain_wake_records();
}

#[test]
fn timerfd_schedule_skips_a_clock_the_host_cannot_read() {
    let mut p = Process::new(174);
    let mut h = MockHostIO::new();
    h.clock_time = (3_000, 0);
    let timer = sys_timerfd_create(&mut p, 1, O_NONBLOCK).unwrap();
    sys_timerfd_settime(&mut p, &mut h, timer, 0, 0, 0, 1, 0).unwrap();
    h.clock_error = Some(Errno::EINVAL);
    // Neither call fails: the kernel's other deadlines must still be served.
    assert_eq!(timerfd_next_timeout_ns(&mut h), None);
    assert!(!timerfd_fire_due(&mut h));
    h.clock_error = None;
    drain_wake_records();
    drop(p);
}

#[test]
fn eventfd_counter_changes_wake_untargeted_waiters() {
    use wasm_posix_shared::wakeup_event_wire::{IDX_FENCE_READY, TYPE_READABLE};
    let mut p = Process::new(175);
    let mut h = MockHostIO::new();
    let fd = sys_eventfd2(&mut p, 0, O_NONBLOCK).unwrap();
    drain_wake_records();
    // Every write wakes blocked readers, as Linux's eventfd_write does.
    sys_write(&mut p, &mut h, fd, &1u64.to_le_bytes()).unwrap();
    assert_eq!(drain_wake_records(), [(IDX_FENCE_READY, TYPE_READABLE)]);
    // A read with no writer that could be waiting raises nothing.
    assert_eq!(sys_read(&mut p, &mut h, fd, &mut [0; 8]), Ok(8));
    assert!(drain_wake_records().is_empty());
    // A refused write leaves a writer to wake on the next read.
    sys_write(&mut p, &mut h, fd, &(u64::MAX - 2).to_le_bytes()).unwrap();
    drain_wake_records();
    assert_eq!(
        sys_write(&mut p, &mut h, fd, &2u64.to_le_bytes()),
        Err(Errno::EAGAIN)
    );
    assert!(drain_wake_records().is_empty());
    assert_eq!(sys_read(&mut p, &mut h, fd, &mut [0; 8]), Ok(8));
    assert_eq!(drain_wake_records(), [(IDX_FENCE_READY, TYPE_READABLE)]);
    // A saturated counter is not writable for a poller either.
    sys_write(&mut p, &mut h, fd, &(u64::MAX - 1).to_le_bytes()).unwrap();
    drain_wake_records();
    assert_eq!(sys_read(&mut p, &mut h, fd, &mut [0; 8]), Ok(8));
    assert_eq!(drain_wake_records(), [(IDX_FENCE_READY, TYPE_READABLE)]);
}

fn epoll_ready_snapshot(p: &Process, fd: i32) -> (usize, usize, Vec<u64>) {
    let idx = epoll_index(p, fd).unwrap();
    crate::descriptor_backing::with_epolls(|t| {
        let ep = t.get(idx).unwrap();
        let mut next = ep.ready_head;
        let mut registrations = Vec::new();
        while let Some(slot) = next {
            let i = &ep.interests[slot];
            assert!(i.queued);
            assert!(!registrations.contains(&i.registration));
            registrations.push(i.registration);
            next = i.ready_next;
        }
        assert_eq!(registrations.len(), ep.ready_count);
        (ep.interests.len(), ep.sampled.len(), registrations)
    })
}

#[test]
fn epoll_sparse_notifications_and_delivery_visit_only_candidates() {
    use core::sync::atomic::Ordering;
    let mut p = Process::new(151);
    let mut h = MockHostIO::new();
    let ep = sys_epoll_create1(&mut p, 0).unwrap();
    let mut fds = Vec::new();
    for data in 0..256 {
        let fd = sys_eventfd2(&mut p, 0, O_NONBLOCK).unwrap();
        sys_epoll_ctl(&mut p, ep, 1, fd, EPOLLIN, data).unwrap();
        fds.push(fd);
    }
    assert!(batch(&mut p, &mut h, ep, 256).is_empty());
    assert_eq!(epoll_ready_snapshot(&p, ep), (256, 0, vec![]));
    crate::epoll::READINESS_CHECKS.store(0, Ordering::Relaxed);
    for _ in 0..8 {
        assert!(batch(&mut p, &mut h, ep, 1).is_empty());
    }
    assert_eq!(crate::epoll::READINESS_CHECKS.load(Ordering::Relaxed), 0);
    crate::descriptor_backing::with_epolls(|t| t.notification_visits = 0);
    for _ in 0..100 {
        sys_write(&mut p, &mut h, fds[137], &1u64.to_le_bytes()).unwrap();
    }
    assert_eq!(epoll_ready_snapshot(&p, ep).2.len(), 1);
    assert_eq!(
        crate::descriptor_backing::with_epolls(|t| t.notification_visits),
        100
    );
    assert_eq!(batch(&mut p, &mut h, ep, 256), [(EPOLLIN, 137)]);
    assert_eq!(crate::epoll::READINESS_CHECKS.load(Ordering::Relaxed), 1);
    assert_eq!(batch(&mut p, &mut h, ep, 256), [(EPOLLIN, 137)]);
    let mut value = [0; 8];
    sys_read(&mut p, &mut h, fds[137], &mut value).unwrap();
    assert!(batch(&mut p, &mut h, ep, 256).is_empty());
    assert!(epoll_ready_snapshot(&p, ep).2.is_empty());
}

#[test]
fn epoll_dense_removal_repairs_queue_and_index_before_slot_reuse() {
    for flags in [0, EPOLLET, EPOLLONESHOT, EPOLLET | EPOLLONESHOT] {
        let mut p = Process::new(152);
        let mut h = MockHostIO::new();
        let ep = sys_epoll_create1(&mut p, 0).unwrap();
        let mut fds = Vec::new();
        for data in 0..32 {
            let fd = sys_eventfd2(&mut p, 1, O_NONBLOCK).unwrap();
            sys_epoll_ctl(&mut p, ep, 1, fd, EPOLLIN | flags, data).unwrap();
            fds.push(fd);
        }
        // Remove head, middle and tail while queued; swap_remove moves a
        // candidate whose predecessor/successor can be the removed slot.
        for slot in [0, 16, 31] {
            sys_epoll_ctl(&mut p, ep, 2, fds[slot], 0, 0).unwrap();
        }
        assert_eq!(epoll_ready_snapshot(&p, ep).2.len(), 29);
        let got = batch(&mut p, &mut h, ep, 64);
        assert_eq!(got.len(), 29);
        assert!(got.iter().all(|(_, data)| ![0, 16, 31].contains(data)));
        assert_eq!(
            got.iter()
                .map(|(_, data)| *data)
                .collect::<alloc::collections::BTreeSet<_>>()
                .len(),
            29
        );
        for fd in fds {
            sys_close(&mut p, &mut h, fd).unwrap();
        }
        assert_eq!(epoll_ready_snapshot(&p, ep), (0, 0, vec![]));
        let fd = sys_eventfd2(&mut p, 0, O_NONBLOCK).unwrap();
        sys_epoll_ctl(&mut p, ep, 1, fd, EPOLLIN | flags, 99).unwrap();
        assert!(batch(&mut p, &mut h, ep, 1).is_empty());
        sys_write(&mut p, &mut h, fd, &1u64.to_le_bytes()).unwrap();
        assert_eq!(batch(&mut p, &mut h, ep, 1), [(EPOLLIN, 99)]);
    }
}

#[test]
fn epoll_index_allocation_failure_preserves_add_mod_and_retires_storage() {
    for successes in 0..2 {
        let mut p = Process::new(153);
        let mut h = MockHostIO::new();
        let before = crate::descriptor_backing::with_epolls(|t| t.subscription_count());
        let ep = sys_epoll_create1(&mut p, 0).unwrap();
        let fd = sys_eventfd2(&mut p, 1, O_NONBLOCK).unwrap();
        crate::prepared_map::fail_after_allocations(successes);
        assert_eq!(
            sys_epoll_ctl(&mut p, ep, 1, fd, EPOLLIN, 8),
            Err(Errno::ENOMEM)
        );
        crate::prepared_map::fail_after_allocations(usize::MAX);
        assert_eq!(epoll_ready_snapshot(&p, ep), (0, 0, vec![]));
        assert_eq!(
            crate::descriptor_backing::with_epolls(|t| t.subscription_count()),
            before
        );
        sys_epoll_ctl(&mut p, ep, 1, fd, EPOLLIN | EPOLLET | EPOLLONESHOT, 9).unwrap();
        let snapshot = epoll_ready_snapshot(&p, ep);
        crate::prepared_map::fail_after_allocations(successes);
        assert_eq!(
            sys_epoll_ctl(&mut p, ep, 3, fd, EPOLLOUT, 10),
            Err(Errno::ENOMEM)
        );
        crate::prepared_map::fail_after_allocations(usize::MAX);
        assert_eq!(epoll_ready_snapshot(&p, ep), snapshot);
        assert_eq!(batch(&mut p, &mut h, ep, 1), [(EPOLLIN, 9)]);
        assert!(batch(&mut p, &mut h, ep, 1).is_empty());
        sys_close(&mut p, &mut h, ep).unwrap();
        assert_eq!(
            crate::descriptor_backing::with_epolls(|t| t.subscription_count()),
            before
        );
        sys_close(&mut p, &mut h, fd).unwrap();
    }
}

#[test]
fn epoll_nested_repeated_edges_and_empty_wait_registration_raise_host_wake() {
    let mut p = Process::new(154);
    let mut h = MockHostIO::new();
    let child = sys_epoll_create1(&mut p, 0).unwrap();
    let parent = sys_epoll_create1(&mut p, 0).unwrap();
    sys_epoll_ctl(&mut p, parent, 1, child, EPOLLIN | EPOLLET, 1).unwrap();
    assert!(batch(&mut p, &mut h, parent, 1).is_empty());
    assert_eq!(
        sys_epoll_pwait(&mut p, &mut h, parent, 1, -1, None),
        Err(Errno::EAGAIN)
    );
    let mut wake = [0; 1024];
    while crate::wakeup::drain(&mut wake, 128) != 0 {}
    let fd = sys_eventfd2(&mut p, 1, O_NONBLOCK).unwrap();
    sys_epoll_ctl(&mut p, child, 1, fd, EPOLLIN, 2).unwrap();
    assert!(crate::wakeup::drain(&mut wake, 128) > 0);
    assert_eq!(batch(&mut p, &mut h, parent, 1), [(EPOLLIN, 1)]);
    assert!(batch(&mut p, &mut h, parent, 1).is_empty());
    // The level child stayed queued after the outer ET candidate was
    // consumed. Coalescing the child must not hide a later parent edge.
    sys_write(&mut p, &mut h, fd, &1u64.to_le_bytes()).unwrap();
    assert_eq!(batch(&mut p, &mut h, parent, 1), [(EPOLLIN, 1)]);
}

#[test]
fn epoll_partial_allocation_failure_keeps_the_completed_batch() {
    for successes in [0, 1] {
        let mut p = Process::new(172);
        let mut h = MockHostIO::new();
        let ep = sys_epoll_create1(&mut p, 0).unwrap();
        for data in [1, 2] {
            let fd = sys_eventfd2(&mut p, 1, O_NONBLOCK).unwrap();
            sys_epoll_ctl(&mut p, ep, 1, fd, EPOLLIN | EPOLLET | EPOLLONESHOT, data).unwrap();
        }
        crate::epoll::SNAPSHOT_FAILURE_AFTER
            .store(successes, core::sync::atomic::Ordering::Relaxed);
        let result = sys_epoll_pwait(&mut p, &mut h, ep, 2, 0, None);
        crate::epoll::SNAPSHOT_FAILURE_AFTER
            .store(usize::MAX, core::sync::atomic::Ordering::Relaxed);
        if successes == 0 {
            assert_eq!(result, Err(Errno::ENOMEM));
            assert_eq!(batch(&mut p, &mut h, ep, 2), [(EPOLLIN, 1), (EPOLLIN, 2)]);
        } else {
            assert_eq!(result, Ok((1, vec![(EPOLLIN, 1)])));
            assert_eq!(batch(&mut p, &mut h, ep, 2), [(EPOLLIN, 2)]);
        }
        assert!(batch(&mut p, &mut h, ep, 2).is_empty());
    }
}

#[test]
fn epoll_host_pipe_probe_retains_unknown_provider_boundary() {
    let mut p = Process::new(173);
    let mut h = MockHostIO::new();
    let ep = sys_epoll_create1(&mut p, 0).unwrap();
    // Fixture fd 0 is host-delegated (no kernel pipe source). PRI is not
    // ready, so the ordinary call parks; strict observation cannot certify
    // a host pipe even with no candidate in the queue.
    sys_epoll_ctl(&mut p, ep, 1, 0, EPOLLPRI, 8).unwrap();
    assert_eq!(
        sys_epoll_pwait(&mut p, &mut h, ep, 1, -1, None),
        Err(Errno::EAGAIN)
    );
    let token = retained_epoll_token(&p);
    let tid = current_tid_for_process(&p);
    assert_eq!(
        epoll_wait_still_blocked(&mut p, &mut h, tid, token, &mut []),
        Err(Errno::EOPNOTSUPP)
    );
}

#[test]
fn epoll_del_needs_no_source_allocation_and_refused_ctl_is_transactional() {
    let mut p = Process::new(174);
    let mut h = MockHostIO::new();
    let ep = sys_epoll_create1(&mut p, 0).unwrap();
    let first = sys_eventfd2(&mut p, 1, O_NONBLOCK).unwrap();
    let second = sys_eventfd2(&mut p, 1, O_NONBLOCK).unwrap();
    sys_epoll_ctl(&mut p, ep, 1, first, EPOLLIN | EPOLLONESHOT, 1).unwrap();
    crate::epoll::REFUSE_SOURCE_COLLECTION.store(true, core::sync::atomic::Ordering::Relaxed);
    let add = sys_epoll_ctl(&mut p, ep, 1, second, EPOLLIN, 2);
    let modify = sys_epoll_ctl(&mut p, ep, 3, first, EPOLLIN, 3);
    let delete = sys_epoll_ctl(&mut p, ep, 2, first, 0, 0);
    crate::epoll::REFUSE_SOURCE_COLLECTION.store(false, core::sync::atomic::Ordering::Relaxed);
    assert_eq!(add, Err(Errno::ENOMEM));
    assert_eq!(modify, Err(Errno::ENOMEM));
    assert_eq!(delete, Ok(()));
    assert!(batch(&mut p, &mut h, ep, 2).is_empty());
}

#[test]
fn epoll_disabled_sampler_needs_no_candidate_allocation() {
    let mut p = Process::new(175);
    let mut h = MockHostIO::new();
    let ep = sys_epoll_create1(&mut p, 0).unwrap();
    sys_epoll_ctl(&mut p, ep, 1, 0, EPOLLIN | EPOLLONESHOT, 9).unwrap();
    assert_eq!(batch(&mut p, &mut h, ep, 1), [(EPOLLIN, 9)]);
    crate::epoll::SNAPSHOT_FAILURE_AFTER.store(0, core::sync::atomic::Ordering::Relaxed);
    let result = sys_epoll_pwait(&mut p, &mut h, ep, 1, 0, None);
    crate::epoll::SNAPSHOT_FAILURE_AFTER.store(usize::MAX, core::sync::atomic::Ordering::Relaxed);
    assert_eq!(result, Ok((0, vec![])));
}
