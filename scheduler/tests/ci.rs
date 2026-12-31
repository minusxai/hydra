// Outcomes the proofs leave open.
use scheduler::{hosted_dispatch, worker_action, HostedDispatch};

#[test]
fn a_finished_job_is_left_alone_and_a_cancelled_one_is_not_sent() {
    assert!(matches!(
        hosted_dispatch(true, false, false),
        HostedDispatch::Ignore
    ));
    assert!(matches!(
        hosted_dispatch(false, false, true),
        HostedDispatch::Cancel
    ));
}

#[test]
fn a_running_listener_is_stopped_only_to_retire_it() {
    assert_eq!(worker_action(2, false, false, true, true), 5);
    assert_eq!(worker_action(2, false, false, true, false), 0);
}
