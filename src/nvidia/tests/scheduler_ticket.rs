//! 621.01 legacy interrupt service using constructed tickets. A ticket
//! belongs to a registered lane. Windows fence IDs can have arbitrary gaps.
use nv_win_core::{
    paging::completion::Phase::{Cleaned, Processed},
    scheduler::{
        Observation::{Polled, Synchronized},
        Retirement::{Callback, Report},
        SubmissionRecord, TicketError, Tracking, HOLD,
    },
};

fn issue(t: &mut Tracking, sequence: u32, fence: u32) -> u32 {
    let ticket = t
        .accept(SubmissionRecord::new(sequence, fence, 5, true))
        .unwrap();
    assert!(t.begin_issue(ticket, 9, 23));
    assert!(t.end_issue(ticket, false));
    ticket
}

#[test]
fn completion_and_cleanup_have_distinct_cursor_boundaries() {
    let mut t = Tracking::new();
    issue(&mut t, 1, 700);
    issue(&mut t, 2, 900);
    issue(&mut t, 3, 3500);
    for count in 1..=2 {
        assert_eq!(
            t.retire_ticket(Polled, 0, || panic!(), |_, _, _| panic!()),
            Ok(None)
        );
        assert_eq!(t.front().unwrap().poll_count, count);
    }
    let mut events = Vec::new();
    let result = t.retire_ticket(
        Polled,
        2,
        || Some(57),
        |event, r, s| {
            events.push((
                event,
                r.poll_count,
                s.processed,
                s.outstanding,
                s.fence,
                s.last_sequence,
                s.cleaned,
            ));
        },
    );
    assert_eq!(result, Ok(Some(900)));
    assert_eq!(
        events,
        [
            (Callback(Processed), 3, 1, 2, 0, 0, 0),
            (Report, 3, 1, 2, 700, 1, 0),
            (Callback(Processed), 0, 2, 1, 700, 1, 0),
            (Report, 0, 2, 1, 900, 2, 0),
            (Callback(Cleaned), 3, 2, 1, 900, 2, 1),
            (Callback(Cleaned), 0, 2, 1, 900, 2, 2),
        ]
    );
    assert_eq!(t.front().unwrap().fence, 3500);
    assert_eq!(t.cursors().cleanup_fence, 900);
    assert_eq!(
        t.retire_ticket(Polled, 900, || panic!(), |_, _, _| panic!()),
        Err(TicketError::Window)
    );
    assert_eq!(
        t.retire_ticket(Polled, 1, || panic!(), |_, _, _| panic!()),
        Err(TicketError::Window)
    );
    assert_eq!(t.front().unwrap().poll_count, 0);
    assert_eq!(
        t.retire_ticket(
            Synchronized,
            3,
            || None,
            |_, r, _| assert_eq!(r.poll_count, 0)
        ),
        Ok(Some(3500))
    );
}

#[test]
fn delta_32_is_admitted_only_in_polling_service() {
    for (source, delta, valid) in [
        (Synchronized, 31, true),
        (Synchronized, 32, false),
        (Polled, 32, true),
        (Polled, 33, false),
        (Polled, u32::MAX, false),
    ] {
        let mut t = Tracking::new();
        for s in 1..=33 {
            issue(&mut t, s, s * 99);
        }
        let mut callbacks = 0;
        let result = t.retire_ticket(
            source,
            delta,
            || None,
            |e, r, _| {
                if e == Callback(Processed) {
                    callbacks += 1;
                    assert_eq!(
                        r.poll_count,
                        u32::from(matches!(source, Polled) && r.sequence == 1)
                    );
                }
            },
        );
        if valid {
            assert_eq!(result, Ok(Some(99 * delta)));
            assert_eq!(callbacks, delta);
        } else {
            assert_eq!(result, Err(TicketError::Window));
            assert_eq!(callbacks, 0);
            assert_eq!(t.front().unwrap().poll_count, 0);
            assert_eq!(t.cursors().outstanding, 33);
        }
    }
}

#[test]
fn holds_gaps_lost_owners_and_unissued_tickets_do_not_signal() {
    let mut t = Tracking::new();
    let first = issue(&mut t, 1, 700);
    issue(&mut t, 2, 900);
    t.record(first).unwrap().flags |= HOLD;
    assert_eq!(
        t.retire_ticket(Polled, 2, || panic!(), |_, _, _| panic!()),
        Ok(None)
    );
    assert_eq!(t.front().unwrap().poll_count, 1);
    t.record(first).unwrap().flags &= !HOLD;
    assert_eq!(
        t.retire_ticket(Polled, 3, || panic!(), |_, _, _| panic!()),
        Err(TicketError::Ownership)
    );
    t.withdraw(5);
    assert_eq!(
        t.retire_ticket(Polled, 1, || panic!(), |_, _, _| panic!()),
        Err(TicketError::Ownership)
    );
    t.clear();
    issue(&mut t, 1, 500);
    issue(&mut t, 3, 700);
    assert_eq!(
        t.retire_ticket(Polled, 2, || panic!(), |_, _, _| panic!()),
        Err(TicketError::Ownership)
    );
    assert_eq!(t.cursors().processed, 0);
    t.clear();
    t.accept(SubmissionRecord::new(1, 700, 5, true)).unwrap();
    assert_eq!(
        t.retire_ticket(Polled, 1, || panic!(), |_, _, _| panic!()),
        Err(TicketError::Ownership)
    );
}
