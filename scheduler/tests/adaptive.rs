// Check selection independently of worker ordering and runtime telemetry.
use scheduler::{estimate, explore, near, replace, update, AdmitCheck, ReplaceCheck};

#[test]
fn even_the_best_scoring_challenger_must_fit_every_resource() {
    for (index, bad) in [
        (0, 0),
        (1, 0),
        (3, 2),
        (5, 7),
        (7, 0),
        (9, 0),
        (11, 0),
        (13, 0),
    ] {
        let mut fields = [1, 1, 1, 1, 8, 8, 1, 2, 1, 1, 1, 2, 1, 2];
        fields[index] = bad;
        let [ready, ok, required, arch, gpu, available, cpu, usable, service, permanent, ram, memory, disk, storage] =
            fields;
        for occupied in [false, true] {
            for exploration in [false, true] {
                assert!(!replace(ReplaceCheck {
                    candidate: AdmitCheck {
                        ready: ready != 0,
                        compatible: ok != 0,
                        required,
                        arch,
                        gpu,
                        available,
                        cpu,
                        usable,
                        service,
                        permanent,
                        ram,
                        memory,
                        disk,
                        storage,
                    },
                    occupied,
                    explore: exploration,
                    cost: 0,
                    best: 100,
                    rank: 0,
                    best_rank: 100,
                }));
            }
        }
    }
}

#[test]
fn exploration_and_cost_ceiling_are_inclusive_at_the_boundary() {
    assert_eq!(
        (0..1000).filter(|&draw| explore(true, true, draw)).count(),
        50
    );
    assert!(near(125, 100));
    assert!(!near(126, 100));
    assert_eq!(estimate(86_400_000, 86_400_000, 100, 100, 0), 345_600_000);
    assert_eq!(estimate(1, 1, 101, 0, 0), u32::MAX);
    assert_eq!(estimate(1000, 150, 0, 20, 0), 1350);
    assert_eq!(estimate(1000, 150, 0, 20, 20), 1150);
    assert_eq!(estimate(1000, 150, 0, 0, 100), 150);
    assert_eq!(update(0, 100), 25);
    assert_eq!(update(u32::MAX, u32::MAX), u32::MAX);
}
